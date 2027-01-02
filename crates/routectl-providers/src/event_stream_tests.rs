//! The events, and the end, read from one byte stream however it is split
//! into chunks.

use std::io;

use bytes::Bytes;
use futures::{FutureExt, StreamExt, executor::block_on, stream};

use super::{ReadError, events};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Clean,
    Stopped,
    Unreadable,
}

type Read = (Vec<(String, String)>, End);

/// A name, the bytes sent, and the events read from them.
type Row<B> = (&'static str, B, &'static [(&'static str, &'static str)]);

/// Everything read from `chunks`, then a transport error when `breaks`.
fn read(chunks: &[&[u8]], breaks: bool) -> Read {
    let sent = chunks.iter().map(|c| Ok(Bytes::copy_from_slice(c)));
    let broken = breaks.then(|| Err(io::Error::other("reset")));
    let mut reader = Box::pin(events(stream::iter(sent.chain(broken).collect::<Vec<_>>())));
    let mut seen = Vec::new();
    let end = loop {
        match block_on(reader.next()) {
            Some(Ok(event)) => seen.push((event.event, event.data)),
            Some(Err(ReadError::Stopped(_))) => break End::Stopped,
            Some(Err(ReadError::Unreadable(_))) => break End::Unreadable,
            None => break End::Clean,
        }
    };
    assert!(block_on(reader.next()).is_none(), "nothing follows the end");
    (seen, end)
}

/// Assert that `body` reads as `events` and `end`: whole, in two chunks split
/// at every byte with an empty one between them, and one byte a chunk.
fn assert_reads(name: &str, body: &[u8], breaks: bool, events: &[(&str, &str)], end: End) {
    let expected: Read = (
        events
            .iter()
            .map(|(event, data)| ((*event).to_owned(), (*data).to_owned()))
            .collect(),
        end,
    );
    assert_eq!(read(&[body], breaks), expected, "{name}, whole");
    for at in 0..=body.len() {
        let (head, tail) = body.split_at(at);
        assert_eq!(
            read(&[head, b"", tail], breaks),
            expected,
            "{name}, split at {at}"
        );
    }
    let single: Vec<&[u8]> = body.chunks(1).collect();
    assert_eq!(read(&single, breaks), expected, "{name}, byte by byte");
}

#[test]
fn a_well_formed_stream_reads_the_same_in_any_chunks() {
    let rows: &[Row<&str>] = &[
        (
            "LF",
            "event: a\ndata: x\n\ndata: y\n\n",
            &[("a", "x"), ("message", "y")],
        ),
        (
            "CRLF",
            "event: a\r\ndata: x\r\n\r\ndata: y\r\n\r\n",
            &[("a", "x"), ("message", "y")],
        ),
        (
            "CR",
            "event: a\rdata: x\r\rdata: y\r\r",
            &[("a", "x"), ("message", "y")],
        ),
        (
            "several data lines",
            "data: x\ndata:  y\ndata:z\n\n",
            &[("message", "x\n y\nz")],
        ),
        (
            "empty data",
            "event: a\ndata:\n\ndata\n\n",
            &[("a", ""), ("message", "")],
        ),
        (
            "no data",
            "event: a\n\nid: 7\n\nretry: 9\n\ndata: x\n\n",
            &[("message", "x")],
        ),
        (
            "empty event name",
            "event:\ndata: x\n\n",
            &[("message", "x")],
        ),
        (
            "comments",
            ": a\n\n:\ndata: x\n: b\ndata: y\n\n",
            &[("message", "x\ny")],
        ),
        (
            "unknown fields",
            "other: v\nData: v\ndata: x\nbare\n\n",
            &[("message", "x")],
        ),
        (
            "other scripts",
            "data: caf\u{e9} \u{20ac} \u{1f600}\n\n",
            &[("message", "caf\u{e9} \u{20ac} \u{1f600}")],
        ),
        (
            "characters of every length side by side",
            "data: \u{e9}\u{e9}a\u{20ac}\u{e9}\u{1f600}\u{1f600}\n\n",
            &[("message", "\u{e9}\u{e9}a\u{20ac}\u{e9}\u{1f600}\u{1f600}")],
        ),
        ("a leading mark", "\u{feff}data: x\n\n", &[("message", "x")]),
        ("a leading mark alone", "\u{feff}", &[]),
        (
            "a mark in the text",
            "data: x\u{feff}\n\ndata: \u{feff}y\n\n",
            &[("message", "x\u{feff}"), ("message", "\u{feff}y")],
        ),
        (
            "a mark on a later line",
            "data: x\n\u{feff}data: y\n\n",
            &[("message", "x")],
        ),
        (
            "no blank line at the end",
            "data: x\n\ndata: y\n",
            &[("message", "x")],
        ),
        (
            "an unfinished last line",
            "data: x\n\ndata: y",
            &[("message", "x")],
        ),
        ("nothing", "", &[]),
    ];
    for (name, body, events) in rows {
        assert_reads(name, body.as_bytes(), false, events, End::Clean);
    }
}

#[test]
fn a_last_event_closed_by_two_bare_carriage_returns_is_delivered() {
    assert_reads(
        "CR CR",
        b"data: x\r\r",
        false,
        &[("message", "x")],
        End::Clean,
    );
}

#[test]
fn bytes_that_are_not_utf8_end_the_stream_after_the_events_before_them() {
    let rows: &[(&str, &[u8])] = &[
        (
            "in the name `data`",
            b"data: x\n\nda\xffta: TWO\n\ndata: y\n\n",
        ),
        (
            "before the name",
            b"data: x\n\n\xffdata: TWO\n\ndata: y\n\n",
        ),
        (
            "in place of the colon",
            b"data: x\n\ndata\xff TWO\n\ndata: y\n\n",
        ),
        ("in a comment", b"data: x\n\n: \xff\n\ndata: y\n\n"),
        (
            "in an unknown field",
            b"data: x\n\nother: \xff\ndata: y\n\n",
        ),
        ("in an id", b"data: x\n\nid: \xff\ndata: y\n\n"),
        ("in an event name", b"data: x\n\nevent: \xff\ndata: y\n\n"),
        ("in a value", b"data: x\n\ndata: \xff\n\ndata: y\n\n"),
        (
            "in a later data line",
            b"data: x\n\ndata: y\ndata: \xff\n\n",
        ),
        ("before LF", b"data: x\n\ndata: y\xff\n\n"),
        ("after LF", b"data: x\n\ndata: y\n\xff\n"),
        ("before CR", b"data: x\r\rdata: y\xff\r\r"),
        ("after CR", b"data: x\r\rdata: y\r\xff\r"),
        ("between CR and LF", b"data: x\r\n\r\ndata: y\r\xff\n\r\n"),
        ("after CRLF", b"data: x\r\n\r\ndata: y\r\n\xff\r\n"),
        ("right after the event", b"data: x\n\n\xff"),
        ("in an unfinished last line", b"data: x\n\ndata: \xff"),
        (
            "a character its line ends in",
            b"data: x\n\ndata: \xe2\x82\n\ndata: y\n\n",
        ),
        (
            "a character another cuts short",
            b"data: x\n\ndata: \xf0\x9f\xc3\xa9\n\n",
        ),
        (
            "a character without its start",
            b"data: x\n\ndata: \x82\n\n",
        ),
        (
            "before an unfinished character",
            b"data: x\n\ndata: \xff\xe2\x82",
        ),
    ];
    for (name, body) in rows {
        for breaks in [false, true] {
            assert_reads(name, body, breaks, &[("message", "x")], End::Unreadable);
        }
    }
}

#[test]
fn a_byte_that_is_not_utf8_is_reported_while_the_stream_is_open() {
    let sent = stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"data: \xff"))]);

    let mut reader = Box::pin(events(sent.chain(stream::pending())));

    let first = reader.next().now_or_never();
    assert!(
        matches!(first, Some(Some(Err(ReadError::Unreadable(_))))),
        "the error waits for neither the line nor the stream to end"
    );
}

#[test]
fn a_stream_that_ends_inside_a_character_stopped() {
    let one: &[(&str, &str)] = &[("message", "x")];
    let rows: &[Row<&[u8]>] = &[
        ("one byte of two, after an event", b"data: x\n\n\xc3", one),
        (
            "two bytes of three, in a data line",
            b"data: x\n\ndata: \xe2\x82",
            one,
        ),
        ("one byte of four", b"data: x\n\ndata: \xf0", one),
        ("three bytes of four", b"data: x\n\ndata: \xf0\x9f\x98", one),
        ("in a comment", b"data: x\n\n: \xe2", one),
        (
            "after a whole character",
            b"data: x\n\ndata: \xc3\xa9\xe2",
            one,
        ),
        ("inside a leading mark", b"\xef\xbb", &[]),
    ];
    for (name, body, events) in rows {
        assert_reads(name, body, false, events, End::Stopped);
    }
    assert_reads(
        "a whole last character",
        "data: x\n\ndata: \u{1f600}".as_bytes(),
        false,
        one,
        End::Clean,
    );
}

#[test]
fn a_transport_error_ends_the_stream_after_the_events_before_it() {
    let rows: &[(&str, &[u8])] = &[
        ("after an event", b"data: x\n\n"),
        ("inside a line", b"data: x\n\ndata: y"),
        ("inside a character", b"data: x\n\ndata: \xe2"),
    ];
    for (name, body) in rows {
        assert_reads(name, body, true, &[("message", "x")], End::Stopped);
    }
}

#[test]
fn an_error_reads_as_what_happened() {
    let rows: &[(&[u8], bool, &str)] = &[
        (b"", true, "Transport error: reset"),
        (
            b"data: \xe2\x82",
            false,
            "UTF8 error: incomplete utf-8 byte sequence from index 0",
        ),
        (
            b"data: x\xff",
            false,
            "UTF8 error: invalid utf-8 sequence of 1 bytes from index 0",
        ),
    ];
    for (body, breaks, text) in rows {
        let broken = breaks.then(|| Err(io::Error::other("reset")));
        let sent: Vec<_> = std::iter::once(Ok(Bytes::from_static(body)))
            .chain(broken)
            .collect();

        let ends: Vec<_> = block_on(events(stream::iter(sent)).collect());

        let [Err(error)] = ends.as_slice() else {
            panic!("one error: {text}");
        };
        assert_eq!(error.to_string(), *text);
    }
}

#[test]
fn a_long_line_in_small_chunks_is_one_event() {
    let text = "a\u{e9}".repeat(350_000);
    let body = format!("data: {text}\n\ndata: x\n\n");
    let chunks: Vec<&[u8]> = body.as_bytes().chunks(1000).collect();

    let (events, end) = read(&chunks, false);

    assert_eq!(end, End::Clean);
    assert_eq!(events.len(), 2);
    assert!(events[0].1 == text, "the long line arrives whole");
}
