//! The one reading of "the operator's config put this there", for every client
//! format and every egress format whose refusals are read (not Converse's of an
//! unknown field, and none of Gemini's), and the log line that names a
//! `payload_extras` setting routectl left out or replaced.
//!
//! A place is the config's when `payload_extras` sets it and the value there
//! still holds what the config set. The client's body is never compared: on a
//! lane that translates, its paths are not the egress's.

use std::collections::HashSet;

use routectl_core::warn_dedup::{CappedWarnSet, WarnDecision};
use routectl_core::wire_check::IngressDialect;
use routectl_core::{ChatRequest, is_canonical_request_key, sanitize_for_log};
use routectl_providers::openai_compat::PARALLEL_TOOL_CALLS_KEY;
use serde_json::Value;

use super::field_repair::{FIELD_ACTION_DROP_REPAIR, FIELD_ACTION_LOSSY_DROP_REPAIR};
use super::overlays::operator_payload_extras;
use super::rejection_parser::RawPath;
use super::wire_rejection::is_tag_of;
use super::{DispatchMeta, DispatchTarget, Router};
use crate::config::Config;
use crate::state_key::StateKey;

/// What the name in a refusal is, where it fits a setting of the config.
#[derive(Clone, Debug)]
pub(super) enum ConfigRefusal {
    /// The setting with exactly these keys, and no other place.
    Setting(RawPath),
    /// The setting with exactly these keys, named by something else: by an entry of
    /// the list it is, or through the `type` of an object on the way. It is undone
    /// and nothing is learned, since a learned name could not say so.
    Indirect(RawPath),
    /// A setting, and another place of the body too.
    Ambiguous,
}

/// Which setting of the config a refusal names at `named`, read once against
/// `sent`, the body that went out for `req`: a key may itself contain a dot or
/// look like an index, so one name can fit several places. A `type` is read as a
/// step of the name only where the name fits no place by keys and list positions,
/// whoever set that place. A place is the config's when `sent` held its value there
/// and `req` still does: an egress may write the same value itself once it is gone.
/// `None` when no place is the config's.
pub(super) fn refused_setting(
    req: &ChatRequest,
    sent: &Value,
    named: &[String],
) -> Option<ConfigRefusal> {
    let operator = operator_extras(req)?;
    let is_configs = |path: &[String]| sets(req, path) && is_held(operator, sent, path);
    let mut search = Search::default();
    search.walk(sent, named, &Place::default(), &is_configs);
    if search.found.is_empty() {
        search.reads_types = true;
        search.seen.clear();
        search.walk(sent, named, &Place::default(), &is_configs);
    }
    #[cfg(test)]
    WALKED.set(search.walked);
    let place = search.found.iter().find(|place| is_configs(&place.keys))?;
    let keys = RawPath::new(place.keys.iter().map(String::as_str));
    Some(match search.found.len() {
        1 if place.is_indirect => ConfigRefusal::Indirect(keys),
        1 => ConfigRefusal::Setting(keys),
        _ => ConfigRefusal::Ambiguous,
    })
}

#[cfg(test)]
thread_local! {
    /// How many times the last [`refused_setting`] on this thread walked a node.
    pub(super) static WALKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether the config sets `path` and `req` still holds its value there.
pub(super) fn sets<S: AsRef<str>>(req: &ChatRequest, path: &[S]) -> bool {
    is_setting(path)
        && !is_left_out(req, path)
        && operator_extras(req)
            .zip(req.provider_extras.as_ref())
            .is_some_and(|(operator, carried)| is_held(operator, carried, path))
}

/// The dotted path of every setting [`sets`] answers for, each object and each
/// member of it, but none whose key contains a dot: read back, its path names
/// another place.
pub(super) fn dotted_paths(req: &ChatRequest) -> Vec<String> {
    fn collect(set: &Value, held: &Value, parent: &str, out: &mut Vec<String>) {
        for (key, set) in set.as_object().into_iter().flatten() {
            let Some(held) = held.get(key).filter(|held| holds_part_of(set, held)) else {
                continue;
            };
            if key.contains('.') || (parent.is_empty() && is_canonical_request_key(key)) {
                continue;
            }
            let path = if parent.is_empty() {
                key.clone()
            } else {
                format!("{parent}.{key}")
            };
            collect(set, held, &path, out);
            out.push(path);
        }
    }
    let mut paths = Vec::new();
    if let Some((operator, carried)) = operator_extras(req).zip(req.provider_extras.as_ref()) {
        collect(operator, carried, "", &mut paths);
    }
    paths
}

/// Whether `config` sets what a stored `path` names for every model of `lane`,
/// the model's extras laid over the provider entry's as for a request. For a
/// lane no model uses, the entry's own decide. What the egress then leaves out
/// is not read.
pub(super) fn is_setting_of(config: &Config, lane: &StateKey, path: &str) -> bool {
    let keys: Vec<&str> = path.split('.').collect();
    let name = lane.provider_entry();
    let entry = config
        .providers
        .get(name)
        .and_then(|entry| entry.payload_extras());
    let is_sent = |model: Option<&Value>| {
        operator_payload_extras(name, entry, model)
            .is_some_and(|extras| value_at(&extras, &keys).is_some())
    };
    let mut models = config
        .models
        .values()
        .filter(|model| {
            model.upstream == lane.upstream() && config.target_includes(&model.provider, name)
        })
        .peekable();
    is_setting(&keys)
        && if models.peek().is_some() {
            models.all(|model| is_sent(model.payload_extras.as_ref()))
        } else {
            is_sent(None)
        }
}

/// Whether the top-level field of `client`, the request as the client sent it,
/// asks for one tool call per reply.
pub(super) fn asks_one_call(client: &ChatRequest) -> bool {
    routectl_providers::openai_compat::carried_choice(client.provider_extras.as_ref())
        == Some(false)
}

/// Whether the one call per reply the body for `req` states is the client's
/// request, wherever the config set the same choice. `asked` is
/// [`asks_one_call`] of the client's request. With no config value there,
/// whatever the body states is the client's.
pub(super) fn is_one_call_the_clients(req: &ChatRequest, asked: bool) -> bool {
    asked || !sets(req, &[PARALLEL_TOOL_CALLS_KEY]) || one_call_in_tool_choice(req) == Some(true)
}

/// A setting of the config routectl changed on a target. Names only, never a
/// value.
#[derive(Debug, Clone)]
pub struct ConfigSetting {
    provider: String,
    model: String,
    setting: String,
    /// Whether the client set the same field, in any form its format has.
    pub(super) is_clients_too: bool,
}

impl ConfigSetting {
    /// The setting at `path`, sent for `client`, the request as the client sent
    /// it.
    pub(super) fn at<S: AsRef<str>>(
        target: &DispatchTarget,
        client: &ChatRequest,
        path: &[S],
    ) -> Self {
        let keys: Vec<&str> = path.iter().map(AsRef::as_ref).collect();
        let is_in_another_form = match keys.as_slice() {
            [PARALLEL_TOOL_CALLS_KEY] => one_call_in_tool_choice(client).is_some(),
            ["output_config", "effort"] => client
                .reasoning
                .as_ref()
                .is_some_and(|reasoning| reasoning.effort.is_some()),
            _ => false,
        };
        Self {
            provider: target.provider_name.clone(),
            model: target.nickname.clone().unwrap_or_default(),
            setting: keys.join("."),
            is_clients_too: is_in_another_form
                || client
                    .provider_extras
                    .as_ref()
                    .is_some_and(|extras| value_at(extras, &keys).is_some()),
        }
    }
}

/// Distinct settings remembered before new ones stop being warned about.
const SETTING_WARN_CAP: usize = 1024;

/// Provider entry, model, setting, and whether a learned refusal is behind the
/// change: a setting changed both ways gets a line for each.
pub(super) type SettingWarned = CappedWarnSet<(String, String, String, bool)>;

pub(super) fn setting_warned() -> SettingWarned {
    CappedWarnSet::new(SETTING_WARN_CAP)
}

impl Router {
    /// Name each config setting the request behind `meta` changed, once per
    /// [`SettingWarned`] key.
    pub(super) fn warn_config_settings(&self, meta: &DispatchMeta) {
        for record in &meta.field_repairs {
            if let Some(setting) = &record.config {
                let is_removed = matches!(
                    record.action,
                    FIELD_ACTION_DROP_REPAIR | FIELD_ACTION_LOSSY_DROP_REPAIR
                );
                let action = if is_removed { "removed" } else { "replaced" };
                self.warn_config_setting(setting, action, record.learned);
            }
        }
        for record in meta.field_preflight.iter().filter(|record| record.acted) {
            if let Some(setting) = &record.config {
                let is_replaced = record.chosen_level.is_some();
                let action = if is_replaced { "replaced" } else { "removed" };
                self.warn_config_setting(setting, action, true);
            }
        }
        for setting in &meta.config_undone {
            self.warn_config_setting(setting, "undone_not_remembered", false);
        }
    }

    fn warn_config_setting(&self, changed: &ConfigSetting, action: &'static str, learned: bool) {
        let ConfigSetting {
            provider,
            model,
            setting,
            ..
        } = changed;
        let key = (provider.clone(), model.clone(), setting.clone(), learned);
        match self.config_setting_warned.admit(key) {
            WarnDecision::Emit => tracing::warn!(
                provider = %sanitize_for_log(provider),
                model = %sanitize_for_log(model),
                setting = %sanitize_for_log(setting),
                action,
                learned,
                "payload_extras setting refused by the provider"
            ),
            WarnDecision::CapReached { notice: true } => tracing::warn!(
                cap = self.config_setting_warned.cap(),
                "payload_extras setting dedup is full; new settings are no longer warned"
            ),
            WarnDecision::AlreadyWarned | WarnDecision::CapReached { notice: false } => {}
        }
    }
}

fn operator_extras(req: &ChatRequest) -> Option<&Value> {
    req.routectl_internal.operator_payload_extras.as_deref()
}

fn one_call_in_tool_choice(req: &ChatRequest) -> Option<bool> {
    req.tool_choice
        .as_ref()?
        .get("disable_parallel_tool_use")?
        .as_bool()
}

/// Every egress withholds a canonical top-level key from the extras.
fn is_setting<S: AsRef<str>>(path: &[S]) -> bool {
    path.first()
        .is_some_and(|root| !is_canonical_request_key(root.as_ref()))
}

/// Whether the body for `req` never takes `path` from the extras: a Messages body
/// builds its `thinking` from the client's request alone.
fn is_left_out<S: AsRef<str>>(req: &ChatRequest, path: &[S]) -> bool {
    let egress = req.routectl_internal.egress;
    path.first().is_some_and(|root| root.as_ref() == "thinking")
        && egress.is_some_and(|egress| egress.wire_dialect() == Some(IngressDialect::Anthropic))
}

fn value_at<'v, S: AsRef<str>>(root: &'v Value, path: &[S]) -> Option<&'v Value> {
    path.iter()
        .try_fold(root, |node, key| node.as_object()?.get(key.as_ref()))
}

fn is_held<S: AsRef<str>>(operator: &Value, carrier: &Value, path: &[S]) -> bool {
    value_at(operator, path)
        .zip(value_at(carrier, path))
        .is_some_and(|(set, held)| holds_part_of(set, held))
}

/// Whether `held` still holds something of `set`: an object merges with the
/// client's and may have lost members since.
fn holds_part_of(set: &Value, held: &Value) -> bool {
    match (set, held) {
        (Value::Object(set), Value::Object(held)) if !set.is_empty() => set
            .iter()
            .any(|(key, value)| held.get(key).is_some_and(|held| holds_part_of(value, held))),
        _ => set == held,
    }
}

/// A place a name fits: the keys that lead there, and whether the name spells
/// something else on the way.
#[derive(Clone, Default)]
struct Place {
    keys: Vec<String>,
    is_indirect: bool,
}

/// The places found so far for one name.
#[derive(Default)]
struct Search {
    found: Vec<Place>,
    /// Whether a segment may be the `type` of the object it is in.
    reads_types: bool,
    /// The nodes walked, each with how many segments were left. Nothing that
    /// follows depends on how the name was read up to there, and a place is a node
    /// with none left, so each place is found once.
    seen: HashSet<(*const Value, usize)>,
    #[cfg(test)]
    walked: usize,
}

impl Search {
    /// Find every place the dotted `segments` name from `node`, which sits at `at`.
    /// A segment may be a key, a part of a key that contains dots, a position in a
    /// list, or, with `reads_types`, the `type` of the object it is in
    /// ([`is_tag_of`]), which leads nowhere further. A list of the config replaces
    /// the client's whole, so the name of an entry it holds, and of anything below,
    /// is the list.
    fn walk(
        &mut self,
        node: &Value,
        segments: &[String],
        at: &Place,
        is_configs: &impl Fn(&[String]) -> bool,
    ) {
        if !self.seen.insert((std::ptr::from_ref(node), segments.len())) {
            return;
        }
        #[cfg(test)]
        {
            self.walked += 1;
        }
        if segments.is_empty() {
            self.found.push(at.clone());
            return;
        }
        let indirect = || Place {
            is_indirect: true,
            ..at.clone()
        };
        for taken in 1..=segments.len() {
            let (name, rest) = (segments[..taken].join("."), &segments[taken..]);
            let child = match node {
                Value::Object(map) => {
                    if self.reads_types && !at.keys.is_empty() && is_tag_of(map, &name) {
                        self.walk(node, rest, &indirect(), is_configs);
                    }
                    map.get(&name)
                }
                Value::Array(list) => name.parse::<usize>().ok().and_then(|at| list.get(at)),
                _ => None,
            };
            let Some(child) = child else { continue };
            if node.is_array() && is_configs(&at.keys) {
                self.walk(node, &[], &indirect(), is_configs);
                continue;
            }
            let mut next = at.clone();
            next.keys.push(name);
            self.walk(child, rest, &next, is_configs);
        }
    }
}
