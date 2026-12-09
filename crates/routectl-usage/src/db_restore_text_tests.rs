//! Tests that follow the restore text literally, as a user would.

use super::*;

/// The directory and ledger file name the restore text tells the user to
/// work in, read back out of `message`.
fn named_place(message: &str) -> (PathBuf, String) {
    let after_dir = message
        .split_once("look in ")
        .unwrap_or_else(|| panic!("no directory in {message}"))
        .1;
    let (dir, rest) = after_dir
        .split_once(" for copies named ")
        .unwrap_or_else(|| panic!("no copy shape in {message}"));
    let (name, _) = rest
        .split_once(".pre-v<N>")
        .unwrap_or_else(|| panic!("no file name in {message}"));
    (PathBuf::from(dir), name.to_owned())
}

#[cfg(unix)]
/// How the user puts the selected copy in place of the named file.
#[derive(Clone, Copy, Debug)]
enum Replace {
    /// `mv <copy> <file>`.
    Move,
    /// `cp <copy> <file>`, which writes through a symbolic link.
    CopyOver,
}

#[cfg(unix)]
/// Follow `message`: in the directory it names, select the copy its rule
/// selects for `supported`, put it in place of the named file, delete the
/// named `-wal` and `-shm`. Returns the copy's schema version.
fn follow_the_text(message: &str, supported: i64, replace: Replace) -> i64 {
    let (dir, name) = named_place(message);
    let copy = copy_the_rule_selects(&bak_names(&dir), &name, supported)
        .unwrap_or_else(|| panic!("no copy in {} for {message}", dir.display()));
    let copy = dir.join(copy);
    let copy_version = user_version_of(&copy);
    let file = dir.join(&name);
    match replace {
        Replace::Move => std::fs::rename(&copy, &file).expect("mv"),
        Replace::CopyOver => drop(std::fs::copy(&copy, &file).expect("cp")),
    }
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(&file, suffix);
        if sidecar.exists() {
            std::fs::remove_file(sidecar).expect("delete sidecar");
        }
    }
    copy_version
}

#[cfg(unix)]
/// Lift the ledger at `path` past this binary's schema the way a newer
/// daemon that stopped without a checkpoint leaves it: returns the `-wal`
/// bytes that carry the newer version, saved while the connection was open.
fn lift_newer_keeping_its_wal(path: &Path, wal: &Path) -> Vec<u8> {
    let conn = Connection::open(path).expect("raw");
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL; PRAGMA user_version = {}",
        SCHEMA_VERSION + 1
    ))
    .expect("bump");
    let saved = std::fs::read(wal).expect("read wal");
    assert!(
        !saved.is_empty(),
        "premise: the WAL holds the newer version"
    );
    drop(conn);
    saved
}

#[cfg(unix)]
/// Upgrade a previous-version ledger through `opened`, lift it past this
/// binary with a WAL left beside `file` (the file SQLite writes), then follow
/// the restore text this binary shows. Returns (copy version, version read
/// back through `opened`).
fn restore_through(opened: &Path, file: &Path, replace: Replace) -> (i64, i64) {
    previous_ledger(file);
    drop(open_at(opened, at(0), no_prepare).expect("upgrade"));
    let wal = sidecar_path(file, "-wal");
    let newer_wal = lift_newer_keeping_its_wal(opened, &wal);
    let message = open(opened)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();
    std::fs::write(&wal, newer_wal).expect("leave the newer WAL behind");

    let copy_version = follow_the_text(&message, SCHEMA_VERSION, replace);
    (copy_version, user_version_of(opened))
}

#[cfg(unix)]
#[test]
fn following_the_text_restores_the_copy_through_a_symlinked_ledger() {
    // Each row: (name, ledger reached through a link, how the copy is put
    // in place). The unlinked rows are the positive control.
    let cases = [
        ("symlink, mv", true, Replace::Move),
        ("symlink, cp", true, Replace::CopyOver),
        ("plain path, mv", false, Replace::Move),
        ("plain path, cp", false, Replace::CopyOver),
    ];

    for (name, linked, replace) in cases {
        // Arrange: the data lives in one directory, the configured path may
        // be a link to it from another.
        let data = TempDir::new().expect("tempdir");
        let config = TempDir::new().expect("tempdir");
        let file = data.path().join("real.db");
        let opened = if linked {
            let link = config.path().join("usage.db");
            std::os::unix::fs::symlink(&file, &link).expect("symlink");
            link
        } else {
            file.clone()
        };

        // Act
        let (copy_version, restored) = restore_through(&opened, &file, replace);

        // Assert
        assert_eq!(
            copy_version, PREVIOUS,
            "{name}: premise, the copy's version"
        );
        assert_eq!(restored, copy_version, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn restore_text_names_the_link_target_and_its_copies() {
    // Arrange
    let data = TempDir::new().expect("tempdir");
    let config = TempDir::new().expect("tempdir");
    let file = data.path().join("real.db");
    let link = config.path().join("usage.db");
    std::os::unix::fs::symlink(&file, &link).expect("symlink");
    previous_ledger(&file);
    drop(open_at(&link, at(0), no_prepare).expect("upgrade"));
    stamp_newer(&file);

    // Act
    let err = open_readonly(&link).err().expect("too new");
    let message = err.to_string();

    // Assert: the target's directory and name, where the copy and the
    // sidecars SQLite uses are; nothing is written beside the link.
    let target = std::fs::canonicalize(&file).expect("canonical");
    match &err {
        OpenError::VersionTooNew { path, .. } => {
            assert_eq!(*path, target.display().to_string());
        }
        other => panic!("want VersionTooNew, got {other:?}"),
    }
    let (dir, name) = named_place(&message);
    assert_eq!(dir, target.parent().expect("parent"));
    assert_eq!(name, "real.db");
    assert_eq!(
        bak_names(&dir),
        vec![copy_name_of("real.db", PREVIOUS, "20261208T101500Z")]
    );
    assert_eq!(
        entries_beside(config.path(), "usage.db"),
        Vec::<String>::new()
    );
}

#[test]
fn restore_text_without_a_usable_copy_says_to_leave_the_ledger_alone() {
    // Each row: (name, copies beside the ledger, copy the rule selects).
    // The last row is the positive control.
    let newer = SCHEMA_VERSION + 1;
    let usable = copy_name(SCHEMA_VERSION, "20261208T101500Z");
    let cases = [
        ("no copy", vec![], None),
        (
            "only copies newer than supported",
            vec![
                copy_name(newer, "20261208T101500Z"),
                copy_name(newer + 1, "20261209T101500Z"),
            ],
            None,
        ),
        (
            "a copy at the supported version",
            vec![copy_name(newer, "20261209T101500Z"), usable.clone()],
            Some(usable),
        ),
    ];

    for (name, copies, want) in cases {
        // Arrange
        let (dir, path) = temp_db_path();
        drop(open(&path).expect("seed"));
        stamp_newer(&path);
        for copy in &copies {
            std::fs::write(dir.path().join(copy), "copy").expect("copy");
        }

        // Act
        let message = open(&path).err().map(|e| e.to_string()).unwrap_or_default();

        // Assert: the text's rule selects nothing, and the text has the
        // branch for that: leave the files, run a release for this schema.
        let (named_dir, ledger) = named_place(&message);
        let selected = copy_the_rule_selects(&bak_names(&named_dir), &ledger, SCHEMA_VERSION);
        assert_eq!(selected, want, "{name}");
        for phrase in [
            format!("whose <N> is {SCHEMA_VERSION} or lower. If such a copy is there"),
            "If no such copy is there, leave usage.db, usage.db-wal and usage.db-shm as \
             they are"
                .to_owned(),
            format!("run a routectl release that supports schema {newer}"),
            "or restore a backup of your own".to_owned(),
        ] {
            assert!(message.contains(&phrase), "{name}: {phrase:?} in {message}");
        }
    }
}
