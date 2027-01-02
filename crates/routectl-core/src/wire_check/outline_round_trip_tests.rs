//! Writes a synthetic request from the text of an outline alone and checks
//! that it has the same outline.

use super::bodies::{body_of, ordinary_session};
use super::outline;
use super::reader::synthetic_body;
use crate::wire_check::lane::IngressDialect::{Anthropic, Chat, Responses};

#[test]
fn a_request_written_from_an_outline_has_the_same_outline() {
    let rows = [
        ("anthropic", Anthropic, body_of(Anthropic)),
        ("chat", Chat, body_of(Chat)),
        ("responses", Responses, body_of(Responses)),
        ("session", Anthropic, ordinary_session()),
    ];
    for (name, dialect, body) in rows {
        let made = outline(body.to_string().as_bytes(), dialect).expect("an outline");

        let synthetic = synthetic_body(made.as_str(), dialect);
        let again = outline(synthetic.as_bytes(), dialect).expect("an outline");

        assert_ne!(synthetic, body.to_string(), "row {name}");
        assert_eq!(again.as_str(), made.as_str(), "row {name}");
    }
}
