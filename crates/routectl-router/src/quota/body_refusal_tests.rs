//! The name rule and the count cap a refused body's member list obeys.

use super::*;

use serde_json::json;

#[test]
fn a_member_name_keeps_only_its_canonical_characters() {
    let rows = [
        ("plain", "seven_day_opus", "seven_day_opus"),
        ("hyphen and digits", "Rate-Limit-2", "Rate-Limit-2"),
        ("empty", "", ""),
        (
            "escape, newline and every separator",
            "\u{1b}[31m\n,a:b.c=d e\u{e9}body_error=x",
            "??31m??a?b?c?d?e?body_error?x",
        ),
        ("tab and quote", "a\t\"b'", "a??b?"),
        ("zero-width space", "a\u{200b}b", "a?b"),
    ];
    for (name, raw, expected) in rows {
        assert_eq!(sanitize_member_name(raw), expected, "row: {name}");
    }
}

#[test]
fn a_member_name_over_the_cap_is_cut_and_marked() {
    let at_cap = "a".repeat(MAX_LOGGED_NAME_CHARS);
    let cut = format!("{at_cap}~");
    let rows = [
        ("exactly the cap", at_cap.clone(), at_cap.clone()),
        (
            "one over",
            "a".repeat(MAX_LOGGED_NAME_CHARS + 1),
            cut.clone(),
        ),
        ("a thousand", "a".repeat(1_000), cut.clone()),
        (
            "multibyte past the cap counts characters",
            "\u{e9}".repeat(MAX_LOGGED_NAME_CHARS + 1),
            format!("{}~", "?".repeat(MAX_LOGGED_NAME_CHARS)),
        ),
    ];
    for (name, raw, expected) in rows {
        assert_eq!(sanitize_member_name(&raw), expected, "row: {name}");
    }
}

#[test]
fn the_member_list_names_each_json_type_in_map_order() {
    let body = json!({
        "s": "x", "n": 1, "b": true, "z": null, "a": [], "o": {}
    });
    let members = body.as_object().expect("an object");

    let list = MemberList::of(members);

    assert_eq!(
        list,
        MemberList {
            listed: "a:array,b:boolean,n:number,o:object,s:string,z:null".into(),
            omitted: 0,
        }
    );
}

#[test]
fn the_member_list_is_capped_by_count_and_says_how_many_it_left_out() {
    let rows = [
        ("at the cap", MAX_LOGGED_MEMBERS, MAX_LOGGED_MEMBERS, 0),
        ("one over", MAX_LOGGED_MEMBERS + 1, MAX_LOGGED_MEMBERS, 1),
        ("forty-two", 42, MAX_LOGGED_MEMBERS, 42 - MAX_LOGGED_MEMBERS),
    ];
    for (name, count, listed, omitted) in rows {
        let members: Map<String, Value> = (0..count)
            .map(|i| (format!("m{i:03}"), Value::Null))
            .collect();

        let list = MemberList::of(&members);

        assert_eq!(list.listed.split(',').count(), listed, "row: {name}");
        assert!(
            list.listed.starts_with("m000:null,m001:null"),
            "row: {name}"
        );
        assert_eq!(list.omitted, omitted, "row: {name}");
    }
}
