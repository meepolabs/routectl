//! `reasoning.exclude` -> Anthropic `thinking.display` egress mapping,
//! and the `routectl_internal.anthropic_thinking_display` carrier that
//! overrides it.
//!
//! The assertions read the SERIALIZED body, not the enum, because
//! `skip_serializing_if` is the mechanism that keeps an absent display
//! off the wire. The enabled shape is reached through an explicit budget;
//! an effort composes the adaptive shape, which carries the display the
//! same way.

use routectl_core::{ChatRequest, ReasoningConfig};
use serde_json::{Value, json};

use super::build_thinking;

fn thinking_body(exclude: Option<bool>) -> Value {
    thinking_body_with_carrier(exclude, None)
}

fn thinking_body_with_carrier(exclude: Option<bool>, carrier: Option<&str>) -> Value {
    let mut req = ChatRequest {
        max_tokens: Some(100_000),
        reasoning: Some(ReasoningConfig {
            max_tokens: Some(20_000),
            exclude,
            ..Default::default()
        }),
        ..Default::default()
    };
    req.routectl_internal.anthropic_thinking_display = carrier.map(str::to_string);
    let thinking = build_thinking(&req).expect("a budget activates thinking");
    serde_json::to_value(&thinking).expect("thinking serializes")
}

#[test]
fn enabled_thinking_serializes_display_omitted_for_exclude_true() {
    let body = thinking_body(Some(true));

    assert_eq!(body["type"], "enabled");
    assert_eq!(body["display"], "omitted");
}

#[test]
fn enabled_thinking_serializes_display_summarized_for_exclude_false() {
    let body = thinking_body(Some(false));

    assert_eq!(body["type"], "enabled");
    assert_eq!(body["display"], "summarized");
}

#[test]
fn enabled_thinking_omits_the_display_key_when_exclude_is_none() {
    // Load-bearing negative. Its positive controls are the two tests
    // above (same builder, same input, display present) -- so a builder
    // that stopped emitting display at all could not make this pass.
    let body = thinking_body(None);

    assert_eq!(body["type"], "enabled");
    assert!(
        body.get("display").is_none(),
        "an absent exclude must leave no display key at all; got {body}"
    );
    assert!(
        body.get("budget_tokens").is_some(),
        "positive control: the enabled shape still carries a budget"
    );
}

#[test]
fn disabled_thinking_never_carries_display() {
    // exclude=true with reasoning off must not smuggle display onto the
    // disabled shape -- display is stamped only where thinking is built.
    let req = ChatRequest {
        max_tokens: Some(100_000),
        reasoning: Some(ReasoningConfig {
            enabled: Some(false),
            exclude: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    let thinking = build_thinking(&req).expect("enabled=false yields the disabled shape");
    let body = serde_json::to_value(&thinking).expect("thinking serializes");

    assert_eq!(body, json!({"type": "disabled"}));
}

#[test]
fn exclude_alone_does_not_activate_thinking() {
    // `exclude` is a display modifier, never an activation signal.
    let req = ChatRequest {
        max_tokens: Some(100_000),
        reasoning: Some(ReasoningConfig {
            exclude: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };

    assert!(
        build_thinking(&req).is_none(),
        "exclude with no enabled/budget/effort must not turn thinking on"
    );
}

// -- carrier ------------------------------------------------------------

#[test]
fn enabled_thinking_forwards_the_carrier_string_verbatim() {
    // "updates" is a value the canonical `exclude` boolean cannot
    // express, so only a verbatim carrier forward can produce it.
    let body = thinking_body_with_carrier(None, Some("updates"));

    assert_eq!(body["type"], "enabled");
    assert_eq!(body["display"], "updates");
}

#[test]
fn carrier_wins_over_a_conflicting_exclude_derivation() {
    // exclude=true derives "omitted"; the carrier must override it,
    // because the carrier holds what the client sent and the boolean is
    // only this hub's lossy model of it.
    let enabled = thinking_body_with_carrier(Some(true), Some("summarized"));
    assert_eq!(enabled["display"], "summarized");
}

#[test]
fn absent_carrier_falls_back_to_the_exclude_derivation() {
    // Positive control for the fallback: same builder, carrier absent,
    // so a build_thinking that read ONLY the carrier could not pass.
    let body = thinking_body_with_carrier(Some(true), None);

    assert_eq!(body["display"], "omitted");
}

#[test]
fn carrier_alone_does_not_activate_thinking() {
    // The carrier is a display modifier, never an activation signal --
    // same contract `exclude` has.
    let mut req = ChatRequest {
        max_tokens: Some(100_000),
        reasoning: Some(ReasoningConfig::default()),
        ..Default::default()
    };
    req.routectl_internal.anthropic_thinking_display = Some("updates".into());

    assert!(
        build_thinking(&req).is_none(),
        "a carrier with no enabled/budget/effort must not turn thinking on"
    );
}

#[test]
fn disabled_thinking_never_carries_the_carrier_string() {
    let mut req = ChatRequest {
        max_tokens: Some(100_000),
        reasoning: Some(ReasoningConfig {
            enabled: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };
    req.routectl_internal.anthropic_thinking_display = Some("updates".into());
    let thinking = build_thinking(&req).expect("enabled=false yields the disabled shape");
    let body = serde_json::to_value(&thinking).expect("thinking serializes");

    assert_eq!(body, json!({"type": "disabled"}));
}
