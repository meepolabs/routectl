//! Whether an absent, a zero and a positive cache-write count stay distinct
//! on the closing usage, and that the counts beside it do not depend on a
//! zero being reported.

use routectl_core::UsageInputSource::{self, ExplicitFinal, VendorOpening};

use super::*;

/// Written tokens of the opening and of the closing usage, when positive.
const OPENED: u32 = 300;
const CLOSED: u32 = 500;

/// What one closing chunk carries.
#[derive(Debug, PartialEq)]
struct Closing {
    write: Option<u32>,
    read: Option<u32>,
    prompt: Option<u32>,
    total: Option<u32>,
    source: Option<UsageInputSource>,
    split: Option<CacheCreation>,
}

fn five_minutes(tokens: u32) -> Option<CacheCreation> {
    Some(CacheCreation::from_lifetimes([(300, tokens)]))
}

/// The closing chunk of each of `closings`, in one stream.
fn closing_chunks(opening: &Value, closings: &[Value]) -> Vec<Closing> {
    let mut state = SseState::default().with_vendor_opening();
    let start = json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [],
        "stop_reason": null, "stop_sequence": null, "usage": opening}});
    state
        .parse_event("t", &start.to_string())
        .expect("start parses");
    closings
        .iter()
        .map(|usage| {
            let event = json!({"type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": usage});
            let chunk = state
                .parse_event("t", &event.to_string())
                .expect("delta parses")
                .expect("a closing chunk");
            let usage = chunk.usage.expect("closing usage");
            Closing {
                write: usage.cache_creation_input_tokens,
                read: usage.cache_read_input_tokens,
                prompt: usage.prompt_tokens,
                total: usage.total_tokens,
                source: chunk.upstream_meta.and_then(|m| m.usage_input_source),
                split: usage.cache_creation,
            }
        })
        .collect()
}

/// An opening usage of 100 uncached tokens and a zero read, its write total
/// repeated as a 5-minute split.
fn opening(write: Option<u32>) -> Value {
    let mut usage = json!({"input_tokens": 100, "output_tokens": 1, "cache_read_input_tokens": 0});
    if let Some(n) = write {
        usage["cache_creation_input_tokens"] = json!(n);
        usage["cache_creation"] = json!({"ephemeral_5m_input_tokens": n});
    }
    usage
}

fn closing(write: Option<u32>, input: Option<u32>) -> Value {
    let mut usage = json!({"output_tokens": 7});
    if let Some(n) = write {
        usage["cache_creation_input_tokens"] = json!(n);
    }
    if let Some(n) = input {
        usage["input_tokens"] = json!(n);
    }
    usage
}

#[test]
fn a_stated_zero_write_is_reported_and_moves_no_other_count() {
    // (opening write, closing write, closing input,
    //  write, prompt total, source, split)
    const O: Option<u32> = Some(OPENED);
    const C: Option<u32> = Some(CLOSED);
    const Z: Option<u32> = Some(0);
    const IN: Option<u32> = Some(120);
    let rows = [
        (None, None, None, None, 100, VendorOpening, None),
        (None, Z, None, Z, 100, VendorOpening, None),
        (None, C, None, C, 600, VendorOpening, None),
        (Z, None, None, Z, 100, VendorOpening, five_minutes(0)),
        (Z, Z, None, Z, 100, VendorOpening, five_minutes(0)),
        (Z, C, None, C, 600, VendorOpening, five_minutes(0)),
        (O, None, None, O, 400, VendorOpening, five_minutes(OPENED)),
        (O, Z, None, O, 400, VendorOpening, five_minutes(OPENED)),
        (O, C, None, C, 600, VendorOpening, five_minutes(OPENED)),
        (None, None, IN, None, 120, ExplicitFinal, None),
        (None, Z, IN, Z, 120, ExplicitFinal, None),
        (None, C, IN, C, 620, ExplicitFinal, None),
        (Z, None, IN, Z, 120, ExplicitFinal, five_minutes(0)),
        (Z, Z, IN, Z, 120, ExplicitFinal, five_minutes(0)),
        (Z, C, IN, C, 620, ExplicitFinal, five_minutes(0)),
        (O, None, IN, O, 420, VendorOpening, five_minutes(OPENED)),
        (O, Z, IN, Z, 120, ExplicitFinal, None),
        (O, C, IN, C, 620, ExplicitFinal, five_minutes(OPENED)),
    ];
    let mut mismatches = Vec::new();
    for (opened, closed, input, write, prompt, source, split) in rows {
        // Act
        let got = closing_chunks(&opening(opened), &[closing(closed, input)]);

        let want = [Closing {
            write,
            read: Some(0),
            prompt: Some(prompt),
            total: Some(prompt + 7),
            source: Some(source),
            split,
        }];
        if got != want {
            mismatches.push(format!(
                "opening {opened:?}, closing {closed:?}, input {input:?}: got {got:?}, want {want:?}"
            ));
        }
    }

    // Assert
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// A consumer replaces the write total and its split together, so a zero
/// total must not go out beside or after what it would erase.
#[test]
fn a_zero_write_never_displaces_a_positive_count_or_a_split() {
    let split_only = |tokens: u32| json!({"output_tokens": 7, "cache_creation": {"ephemeral_5m_input_tokens": tokens}});
    let zero = closing(Some(0), None);
    let output_only = closing(None, None);
    let mut opened_split_only = opening(None);
    opened_split_only["cache_creation"] = json!({"ephemeral_5m_input_tokens": 50});
    // (case, opening, closings, (write, prompt, split) of each closing chunk)
    let rows = [
        (
            "a positive write, then a zero",
            opening(None),
            vec![closing(Some(CLOSED), None), zero.clone()],
            vec![(Some(CLOSED), 600, None), (None, 100, None)],
        ),
        (
            "a positive write over a zero opening, then output only",
            opening(Some(0)),
            vec![closing(Some(CLOSED), None), output_only],
            vec![
                (Some(CLOSED), 600, five_minutes(0)),
                (None, 100, five_minutes(0)),
            ],
        ),
        (
            "a zero, then a zero",
            opening(None),
            vec![zero.clone(), zero.clone()],
            vec![(Some(0), 100, None), (Some(0), 100, None)],
        ),
        (
            "a zero opening with its split, then two zeros",
            opening(Some(0)),
            vec![zero.clone(), zero.clone()],
            vec![
                (Some(0), 100, five_minutes(0)),
                (Some(0), 100, five_minutes(0)),
            ],
        ),
        (
            "a zero, then a positive write",
            opening(None),
            vec![zero.clone(), closing(Some(CLOSED), None)],
            vec![(Some(0), 100, None), (Some(CLOSED), 600, None)],
        ),
        (
            "a positive opening split without a total, then a zero",
            opened_split_only,
            vec![zero.clone()],
            vec![(None, 100, five_minutes(50))],
        ),
        (
            "a zero opening, then a positive split without a total",
            opening(Some(0)),
            vec![split_only(50)],
            vec![(None, 100, five_minutes(50))],
        ),
        (
            "a positive split without a total, then a zero",
            opening(None),
            vec![split_only(50), zero.clone()],
            vec![(None, 100, five_minutes(50)), (None, 100, None)],
        ),
        (
            "a zero split without a total, then a zero",
            opening(None),
            vec![split_only(0), zero],
            vec![(None, 100, five_minutes(0)), (None, 100, None)],
        ),
    ];
    let mut mismatches = Vec::new();
    for (case, opening, closings, want) in rows {
        // Act
        let got = closing_chunks(&opening, &closings);

        let want: Vec<_> = want
            .into_iter()
            .map(|(write, prompt, split)| Closing {
                write,
                read: Some(0),
                prompt: Some(prompt),
                total: Some(prompt + 7),
                source: Some(VendorOpening),
                split,
            })
            .collect();
        if got != want {
            mismatches.push(format!("{case}: got {got:#?}, want {want:#?}"));
        }
    }

    // Assert
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
