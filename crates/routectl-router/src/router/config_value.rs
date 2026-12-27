//! The one reading of "the operator's config put this there", for every
//! egress format and every client format, and the log line that names a
//! `payload_extras` setting routectl left out or replaced.
//!
//! A place is the config's when `payload_extras` sets it and the value there
//! still holds what the config set. The client's body is never compared: on a
//! lane that translates, its paths are not the egress's.

use routectl_core::warn_dedup::{CappedWarnSet, WarnDecision};
use routectl_core::{ChatRequest, is_canonical_request_key, sanitize_for_log};
use routectl_providers::openai_compat::PARALLEL_TOOL_CALLS_KEY;
use serde_json::Value;

use super::field_repair::{FIELD_ACTION_DROP_REPAIR, FIELD_ACTION_LOSSY_DROP_REPAIR};
use super::{DispatchMeta, DispatchTarget, Router};
use crate::config::Config;
use crate::state_key::StateKey;

/// The keys of the config setting a rejection names at `named`, when `sent`,
/// the body that went out for `req`, held the config's value there and `req`
/// still does: an egress may write the same value itself once it is gone.
/// `None` too when the name fits two settings: a key may itself contain a dot.
pub(super) fn refused_setting(
    req: &ChatRequest,
    sent: &Value,
    named: &[String],
) -> Option<Vec<String>> {
    let operator = operator_extras(req)?;
    let mut settings = key_paths(operator, named);
    settings.retain(|path| sets(req, path) && is_held(operator, sent, path));
    (settings.len() == 1).then(|| settings.remove(0))
}

/// Whether the config sets `path` and `req` still holds its value there.
pub(super) fn sets<S: AsRef<str>>(req: &ChatRequest, path: &[S]) -> bool {
    is_setting(path)
        && operator_extras(req)
            .zip(req.provider_extras.as_ref())
            .is_some_and(|(operator, carried)| is_held(operator, carried, path))
}

/// The dotted path of every setting [`sets`] answers for, each object and each
/// member of it, but none whose key contains a dot: read back, its path names
/// another place.
pub(super) fn dotted_paths(req: &ChatRequest) -> Vec<String> {
    fn collect(node: &Value, parent: &[&str], out: &mut Vec<String>) {
        for (key, value) in node.as_object().into_iter().flatten() {
            let path: Vec<&str> = parent.iter().copied().chain([key.as_str()]).collect();
            collect(value, &path, out);
            out.push(path.join("."));
        }
    }
    let mut paths = Vec::new();
    if let Some(operator) = operator_extras(req) {
        collect(operator, &[], &mut paths);
    }
    paths.retain(|path| sets(req, &path.split('.').collect::<Vec<_>>()));
    paths
}

/// Whether `config` sets what a stored `path` names, for the provider entry or
/// a model of `lane`.
pub(super) fn is_setting_of(config: &Config, lane: &StateKey, path: &str) -> bool {
    let keys: Vec<&str> = path.split('.').collect();
    let entry = config
        .providers
        .get(lane.provider_entry())
        .and_then(|entry| entry.payload_extras());
    let models = config
        .models
        .values()
        .filter(|model| model.upstream == lane.upstream())
        .filter_map(|model| model.payload_extras.as_ref());
    is_setting(&keys)
        && entry
            .into_iter()
            .chain(models)
            .any(|extras| value_at(extras, &keys).is_some())
}

/// Whether the client asked for one tool call per reply itself, wherever the
/// config set the same choice. With no config value there, whatever the body
/// states is the client's.
pub(super) fn is_one_call_the_clients(req: &ChatRequest) -> bool {
    !sets(req, &[PARALLEL_TOOL_CALLS_KEY])
        || client_value(req, &[PARALLEL_TOOL_CALLS_KEY]) == Some(&Value::Bool(false))
        || one_call_in_tool_choice(req) == Some(true)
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
    /// The setting at `path` of `req`, read before the change to it.
    pub(super) fn at<S: AsRef<str>>(
        target: &DispatchTarget,
        req: &ChatRequest,
        path: &[S],
    ) -> Self {
        let keys: Vec<&str> = path.iter().map(AsRef::as_ref).collect();
        let is_in_another_form = match keys.as_slice() {
            [PARALLEL_TOOL_CALLS_KEY] => one_call_in_tool_choice(req).is_some(),
            ["output_config", "effort"] => req
                .reasoning
                .as_ref()
                .is_some_and(|reasoning| reasoning.effort.is_some()),
            _ => false,
        };
        Self {
            provider: target.provider_name.clone(),
            model: target.nickname.clone().unwrap_or_default(),
            setting: keys.join("."),
            is_clients_too: is_in_another_form || client_value(req, &keys).is_some(),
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

/// The client's own value at `path`, before the config was laid over it.
fn client_value<'r>(req: &'r ChatRequest, path: &[&str]) -> Option<&'r Value> {
    value_at(
        req.routectl_internal.overlaid_client_extras.as_deref()?,
        path,
    )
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

/// Every way to read the dotted `segments` as keys of `node`.
fn key_paths(node: &Value, segments: &[String]) -> Vec<Vec<String>> {
    if segments.is_empty() {
        return vec![Vec::new()];
    }
    let Some(map) = node.as_object() else {
        return Vec::new();
    };
    (1..=segments.len())
        .filter_map(|taken| {
            let key = segments[..taken].join(".");
            map.get(&key)
                .map(|child| (key, key_paths(child, &segments[taken..])))
        })
        .flat_map(|(key, rests)| {
            rests
                .into_iter()
                .map(move |rest| std::iter::once(key.clone()).chain(rest).collect())
        })
        .collect()
}
