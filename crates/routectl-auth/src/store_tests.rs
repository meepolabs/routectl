use super::UnreadableLogins::{Damaged, NotPermitted, OtherVersion};

#[test]
fn the_advice_names_the_repair_of_its_cause_and_what_removing_the_file_costs() {
    let lost = "every stored login is gone and each needs a new `routectl login`";
    let modes = "make credentials.json readable for the user routectl runs as and no one else \
                 (mode 0600)";
    let no_modes = "make credentials.json readable for the user routectl runs as and no one else";
    let rows = [
        (Damaged, true, "repair credentials.json", "it"),
        (Damaged, false, "repair credentials.json", "it"),
        (NotPermitted, true, modes, "it"),
        (NotPermitted, false, no_modes, "it"),
        (OtherVersion, true, "upgrade routectl", "credentials.json"),
        (OtherVersion, false, "upgrade routectl", "credentials.json"),
    ];
    for (cause, has_modes, repair, file) in rows {
        assert_eq!(
            cause.advice_for(has_modes, ""),
            format!("{repair}; if you remove {file} instead, {lost}"),
            "{cause:?}, modes: {has_modes}"
        );
    }
}

#[test]
fn only_a_routectl_that_started_without_permission_is_told_to_restart() {
    for (cause, restarts) in [
        (Damaged, false),
        (NotPermitted, true),
        (OtherVersion, false),
    ] {
        assert!(!cause.advice().contains("start routectl"), "{cause:?}");
        assert_eq!(
            cause
                .advice_since_start()
                .contains(", then restart routectl; "),
            restarts,
            "{cause:?}"
        );
        let at_start = cause.advice_at_start();
        assert!(
            at_start.contains(", then start routectl again; "),
            "{at_start}"
        );
        assert!(!at_start.contains("restart"), "{at_start}");
    }
}
