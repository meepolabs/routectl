//! Readings of Anthropic-shape tool result blocks shared by the egresses
//! that rebuild them for another wire.
//!
//! An egress whose wire has no media slot at some tool-result position must
//! never let an image or file ride there as text: a base64 payload read as
//! prose costs hundreds of thousands of tokens and carries no image.
//! [`carries_inline_media`] names that class once so every lane tests for it
//! the same way.

use serde_json::{Map, Value};

/// The text a lane leaves where it dropped media it cannot carry, so the
/// model still sees that the tool returned something there.
pub const MEDIA_OMITTED_PLACEHOLDER: &str =
    "[media omitted: this upstream cannot receive it in a tool result]";

/// The text that opens a failed tool result on a wire with no error flag for
/// one.
#[cfg(any(feature = "openai-compat", feature = "openai-responses"))]
pub const FAILED_RESULT_MARK: &str = "Error: ";

/// The text a Claude Code `tool_reference` block becomes on a wire with no
/// content type naming a tool. `None` for any other block, and for a
/// `tool_reference` whose `tool_name` is missing, not a string, or blank.
#[cfg(any(feature = "openai-compat", feature = "openai-responses"))]
pub fn tool_reference_text(block: &Value) -> Option<String> {
    let obj = block.as_object()?;
    if obj.get("type").and_then(Value::as_str) != Some("tool_reference") {
        return None;
    }
    let name = obj
        .get("tool_name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())?;
    Some(format!("Tool reference: {name}"))
}

/// Whether `value` holds inline media bytes anywhere: a base64 `data:` URI,
/// an Anthropic-shape source declaring `type: "base64"` with string `data`,
/// or a Gemini `inlineData` / `inline_data` object with string `data`. A url reference carries no bytes and is
/// not inline media.
pub fn carries_inline_media(value: &Value) -> bool {
    match value {
        Value::String(s) => is_base64_data_uri(s),
        Value::Array(items) => items.iter().any(carries_inline_media),
        Value::Object(map) => {
            is_base64_source(map)
                || is_gemini_inline_data(map.get("inlineData"))
                || is_gemini_inline_data(map.get("inline_data"))
                || map.values().any(carries_inline_media)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

fn is_base64_source(map: &Map<String, Value>) -> bool {
    map.get("type").and_then(Value::as_str) == Some("base64")
        && map.get("data").is_some_and(Value::is_string)
}

fn is_gemini_inline_data(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_object)
        .and_then(|blob| blob.get("data"))
        .is_some_and(Value::is_string)
}

fn is_base64_data_uri(s: &str) -> bool {
    // The scheme and the base64 marker are both case-insensitive; compared
    // as bytes because a byte offset in client text need not be a char
    // boundary.
    const MARKER: &[u8] = b";base64,";
    let bytes = s.as_bytes();
    bytes
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
        && bytes
            .windows(MARKER.len())
            .any(|w| w.eq_ignore_ascii_case(MARKER))
}

/// A realistic screenshot-sized tool result image for the egress tests.
#[cfg(test)]
pub mod fixture {
    use serde_json::Value;

    const SIDE: u32 = 96;

    /// Base64 of a valid 96x96 RGB PNG (about 37 KB of base64): real
    /// signature, IHDR, one IDAT of stored deflate blocks, IEND, all with
    /// real CRCs.
    pub fn png_base64() -> String {
        encode_base64(&png_bytes())
    }

    /// Every string in `wire` that holds `needle`, as `(member key, value)`.
    /// A string inside an array reports the nearest enclosing member key.
    pub fn strings_holding<'a>(wire: &'a Value, needle: &str) -> Vec<(String, &'a str)> {
        let mut out = Vec::new();
        collect(wire, "", needle, &mut out);
        out
    }

    fn collect<'a>(v: &'a Value, key: &str, needle: &str, out: &mut Vec<(String, &'a str)>) {
        match v {
            Value::String(s) if s.contains(needle) => out.push((key.to_string(), s)),
            Value::Array(items) => items.iter().for_each(|i| collect(i, key, needle, out)),
            Value::Object(map) => map.iter().for_each(|(k, c)| collect(c, k, needle, out)),
            _ => {}
        }
    }

    fn png_bytes() -> Vec<u8> {
        let mut raw = Vec::new();
        for y in 0..SIDE {
            raw.push(0);
            for x in 0..SIDE {
                let (x, y) = (x as u8, y as u8);
                raw.extend_from_slice(&[x.wrapping_mul(3), y.wrapping_mul(5), x ^ y]);
            }
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&SIDE.to_be_bytes());
        ihdr.extend_from_slice(&SIDE.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &zlib_stored(&raw));
        chunk(&mut png, b"IEND", &[]);
        png
    }

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = data.chunks(0xFFFF).collect();
        for (i, block) in blocks.iter().enumerate() {
            out.push(u8::from(i + 1 == blocks.len()));
            let len = u16::try_from(block.len()).unwrap_or(u16::MAX);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for byte in data {
            a = (a + u32::from(*byte)) % 65521;
            b = (b + a) % 65521;
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        out
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn encode_base64(data: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for group in data.chunks(3) {
            let n = group
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..4 {
                if i <= group.len() {
                    out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn the_fixture_is_a_png_of_realistic_size() {
        let b64 = png_base64();
        assert!(b64.starts_with("iVBORw0KGgo"), "PNG signature");
        assert!(b64.len() > 30_000, "screenshot-sized, got {}", b64.len());
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::carries_inline_media;

    #[test]
    fn recognizes_every_inline_media_shape_at_any_depth() {
        let rows = [
            (
                "anthropic base64 image",
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}),
            ),
            (
                "anthropic base64 document",
                json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "AAAA"}}),
            ),
            (
                "openai image_url data uri",
                json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}),
            ),
            (
                "uppercase scheme",
                json!({"type": "image_url", "image_url": {"url": "DATA:image/png;base64,AAAA"}}),
            ),
            (
                "openai file data",
                json!({"type": "file", "file": {"file_data": "data:application/pdf;base64,AAAA"}}),
            ),
            (
                "gemini inline data",
                json!({"inlineData": {"mimeType": "image/png", "data": "AAAA"}}),
            ),
            (
                "gemini snake_case inline data",
                json!({"inline_data": {"mime_type": "image/png", "data": "AAAA"}}),
            ),
            (
                "uppercase base64 marker",
                json!("DATA:image/png;BASE64,AAAA"),
            ),
            (
                "mixed-case base64 marker",
                json!({"url": "data:image/png;Base64,AAAA"}),
            ),
            (
                "inside an object nested in an array in an object",
                json!({"result": {"pages": [[{"note": "\u{e9}t\u{e9}"}, {"img": "data:image/png;base64,AAAA"}]]}}),
            ),
            (
                "nested in an unmodeled block",
                json!([{"type": "search_result", "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}]}]),
            ),
            ("bare data uri", json!("data:image/png;base64,AAAA")),
        ];
        for (name, value) in rows {
            assert!(carries_inline_media(&value), "{name}");
        }
    }

    #[test]
    fn accepts_values_that_carry_no_bytes() {
        let rows = [
            ("plain text block", json!({"type": "text", "text": "hello"})),
            (
                "url image source",
                json!({"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}}),
            ),
            (
                "https image_url",
                json!({"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}),
            ),
            (
                "text document source",
                json!({"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "body"}}),
            ),
            (
                "search result",
                json!({"type": "search_result", "source": "https://example.com", "title": "t", "content": [{"type": "text", "text": "x"}]}),
            ),
            ("data scheme without base64", json!("data:text/plain,hello")),
            (
                "prose mentioning a data uri",
                json!("see data:image/png;base64,AAAA"),
            ),
            ("scalar", json!({"result": 42, "ok": true})),
            ("null", json!(null)),
            ("empty array", json!([])),
            ("inlineData null", json!({"inlineData": null})),
            ("inline_data empty object", json!({"inline_data": {}})),
            (
                "inlineData without string data",
                json!({"inlineData": {"mimeType": "image/png", "data": 7}}),
            ),
            (
                "non-ascii text near a base64 word",
                json!({"text": "r\u{e9}sum\u{e9} ;base64, \u{1f600}"}),
            ),
        ];
        for (name, value) in rows {
            assert!(!carries_inline_media(&value), "{name}");
        }
    }
}
