//! The line that shows where the credentials file is.

use super::*;

#[test]
fn the_file_line_shows_a_path_as_it_is_but_for_what_drives_or_hides_text() {
    let long = format!("/home/{}/credentials.json", "d/".repeat(200));
    let rows = [
        ("brackets", "/a (b)/c.json", "/a (b)/c.json"),
        (
            "comma, equals, semicolon",
            "/a,b=c;d/e.json",
            "/a,b=c;d/e.json",
        ),
        ("colon and backtick", "/a:b`c/d.json", "/a:b`c/d.json"),
        ("space", "/a b/c.json", "/a b/c.json"),
        ("not ASCII", "/caf\u{e9}/c.json", "/caf\u{e9}/c.json"),
        ("over 254 bytes", &long, &long),
        ("escape sequence", "/a\u{1b}[31mb/c.json", "/ab/c.json"),
        ("line break", "/a\nb/c.json", "/ab/c.json"),
        ("bidirectional override", "/a\u{202e}b/c.json", "/ab/c.json"),
    ];
    for (case, path, shown) in rows {
        assert_eq!(
            file_line(Path::new(path)),
            format!("       file: {shown}"),
            "{case}"
        );
    }
}

#[test]
fn the_file_line_withholds_what_is_longer_than_any_path() {
    let line = file_line(Path::new(&"a".repeat(5000)));

    assert_eq!(line, "       file: <5000-byte name withheld>");
}
