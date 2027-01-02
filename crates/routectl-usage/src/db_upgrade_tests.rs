//! Tests for one upgrade attempt: the exclusive hold, what is left after each
//! way it can end, and which copies survive.

use super::*;
use crate::test_support::{Losses, drain_writer_with_losses, on_the_blocking_pool};

/// Lower the ledger at `path` to `version`. Only the stamps change: every step
/// skips what is already there, so each one still runs.
fn lower_to(path: &Path, version: i64) {
    Connection::open(path)
        .expect("raw")
        .execute_batch(&format!(
            "UPDATE meta SET value = '{version}' WHERE key = 'schema_version';
             PRAGMA user_version = {version};"
        ))
        .expect("lower");
}

/// Make the step that ends at `version` fail in the ledger at `path`.
fn refuse_step_to(path: &Path, version: i64) {
    Connection::open(path)
        .expect("raw")
        .execute_batch(&format!(
            "CREATE TRIGGER refuse_step BEFORE INSERT ON meta WHEN NEW.value = '{version}'
             BEGIN SELECT RAISE(ABORT, 'step refused'); END;"
        ))
        .expect("trigger");
}

fn allow_every_step(path: &Path) {
    Connection::open(path)
        .expect("raw")
        .execute_batch("DROP TRIGGER refuse_step")
        .expect("drop trigger");
}

/// Two older completed copies beside the ledger, by name.
fn older_copies(dir: &Path) -> Vec<String> {
    let names = vec![
        copy_name(PREVIOUS - 2, "20250101T000000Z"),
        copy_name(PREVIOUS - 1, "20250201T000000Z"),
    ];
    for name in &names {
        std::fs::write(dir.join(name), name).expect("older copy");
    }
    names
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

#[test]
fn failed_attempts_remove_no_completed_copy_and_a_later_success_keeps_two() {
    // Arrange
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let mut expected = older_copies(dir.path());
    refuse_step_to(&path, SCHEMA_VERSION);

    // Act
    for offset in [0, 60, 120] {
        assert!(open_at(&path, at(offset), no_prepare).is_err());
    }

    // Assert
    expected.extend(
        ["20261208T101500Z", "20261208T101600Z", "20261208T101700Z"]
            .map(|stamp| copy_name(PREVIOUS, stamp)),
    );
    assert_eq!(bak_names(dir.path()), sorted(expected));
    allow_every_step(&path);
    drop(open_at(&path, at(180), no_prepare).expect("retry"));
    assert_eq!(
        bak_names(dir.path()),
        ["20261208T101700Z", "20261208T101800Z"].map(|stamp| copy_name(PREVIOUS, stamp))
    );
}

#[test]
fn an_upgrade_that_stops_between_steps_prunes_nothing_until_one_finishes() {
    // Arrange
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    lower_to(&path, PREVIOUS - 2);
    let mut expected = older_copies(dir.path());
    refuse_step_to(&path, SCHEMA_VERSION);

    // Act
    let stopped = open_at(&path, at(0), no_prepare);

    // Assert
    assert!(stopped.is_err());
    assert_eq!(user_version_of(&path), PREVIOUS, "premise: stopped partway");
    let first = copy_name(PREVIOUS - 2, "20261208T101500Z");
    expected.push(first.clone());
    assert_eq!(bak_names(dir.path()), sorted(expected));
    allow_every_step(&path);
    drop(open_at(&path, at(60), no_prepare).expect("retry"));
    assert_eq!(
        bak_names(dir.path()),
        sorted(vec![first, copy_name(PREVIOUS, "20261208T101600Z")])
    );
}

#[test]
fn a_taken_copy_name_moves_the_stamp_forward_and_replaces_nothing() {
    // Each row: (case, the stamps taken before the attempt, the stamp used).
    let cases: [(&str, &[&str], &str); 2] = [
        ("same second", &["20261208T101500Z"], "20261208T101501Z"),
        (
            "clock set back over two copies",
            &["20261208T101500Z", "20261208T101501Z"],
            "20261208T101502Z",
        ),
    ];
    for (case, taken, used) in cases {
        // Arrange: a step that fails, so nothing is pruned.
        let (dir, path) = temp_db_path();
        previous_ledger(&path);
        refuse_step_to(&path, SCHEMA_VERSION);
        for stamp in taken {
            std::fs::write(dir.path().join(copy_name(PREVIOUS, stamp)), stamp).expect("taken");
        }

        // Act
        assert!(open_at(&path, at(0), no_prepare).is_err(), "{case}");

        // Assert
        for stamp in taken {
            let kept = std::fs::read(dir.path().join(copy_name(PREVIOUS, stamp))).expect("kept");
            assert_eq!(kept, stamp.as_bytes(), "{case}: {stamp}");
        }
        let made = dir.path().join(copy_name(PREVIOUS, used));
        assert_eq!(user_version_of(&made), PREVIOUS, "{case}");
        assert_eq!(bak_names(dir.path()).len(), taken.len() + 1, "{case}");
    }
}

/// Puts something at the path given first; the second path is a file or a
/// free name elsewhere, for a link to point to.
type Plant = fn(&Path, &Path);

#[test]
fn an_unfinished_copy_is_never_written_over_what_is_already_there() {
    // Each row: (case, what is put at the unfinished copy's path, whether the
    // other file exists).
    let file: Plant = |at, _| std::fs::write(at, "foreign").expect("file");
    #[cfg(unix)]
    let link: Plant = |at, to| std::os::unix::fs::symlink(to, at).expect("link");
    let cases: &[(&str, Plant, bool)] = &[
        ("a file", file, true),
        #[cfg(unix)]
        ("a link to a file", link, true),
        #[cfg(unix)]
        ("a link to a free name", link, false),
    ];
    for &(case, plant, other_exists) in cases {
        // Arrange: it appears once leftovers have been removed.
        let (dir, path) = temp_db_path();
        previous_ledger(&path);
        let older = older_copies(dir.path());
        let elsewhere = TempDir::new().expect("tempdir");
        let other = elsewhere.path().join("other");
        if other_exists {
            std::fs::write(&other, "other").expect("other");
        }
        let unfinished = format!("{}.partial", copy_name(PREVIOUS, "20261208T101500Z"));
        let planted = dir.path().join(&unfinished);
        let ledger_bytes = std::fs::read(&path).expect("ledger");

        // Act
        let refused = open_with(
            &path,
            &Attempt {
                now: at(0),
                free_room: &|_| {
                    plant(&planted, &other);
                    None
                },
                ..Attempt::default()
            },
        );

        // Assert
        let error = refused.err().expect(case);
        assert!(
            matches!(error, OpenError::CopyAside { .. }),
            "{case}: {error:?}"
        );
        let message = error.to_string();
        for phrase in [
            "usage db not upgraded",
            dir.path().to_str().expect("utf-8"),
            &format!("could not create {unfinished}"),
            "usage is not being recorded; fix the cause and restart",
        ] {
            assert!(message.contains(phrase), "{case}: {phrase:?} in {message}");
        }
        let other_is_unchanged = || {
            let content = std::fs::read_to_string(&other).ok();
            assert_eq!(
                content.as_deref(),
                other_exists.then_some("other"),
                "{case}"
            );
        };
        other_is_unchanged();
        let kind = std::fs::symlink_metadata(&planted).expect(case).file_type();
        assert_eq!(kind.is_symlink(), case != "a file", "{case}");
        if kind.is_file() {
            assert_eq!(std::fs::read(&planted).expect(case), b"foreign", "{case}");
        }
        assert_eq!(
            std::fs::read(&path).expect("ledger"),
            ledger_bytes,
            "{case}"
        );
        assert_eq!(user_version_of(&path), PREVIOUS, "{case}");
        assert_eq!(bak_names(dir.path()), older, "{case}");
        for name in &older {
            let content = std::fs::read(dir.path().join(name)).expect("older copy");
            assert_eq!(content, name.as_bytes(), "{case}: {name}");
        }

        // A restart a second later uses the next name.
        drop(open_at(&path, at(1), no_prepare).expect(case));
        other_is_unchanged();
        assert_eq!(user_version_of(&path), SCHEMA_VERSION, "{case}");
    }
}

#[test]
fn a_copy_name_that_cannot_be_looked_up_is_not_taken_for_free() {
    let (dir, _) = temp_db_path();
    let file = dir.path().join("file");
    std::fs::write(&file, "").expect("file");

    let name = CopyPlace::beside(&file.join("usage.db")).free_name(PREVIOUS, at(0));

    assert!(name.is_err(), "{name:?}");
}

#[test]
fn an_upgrade_starts_only_with_room_for_the_copy_and_the_steps() {
    // Arrange
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let ledger_size = std::fs::metadata(&path).expect("size").len();
    let with_room = |available: Option<u64>| {
        open_with(
            &path,
            &Attempt {
                now: at(0),
                free_room: &|_| available,
                ..Attempt::default()
            },
        )
    };

    // Act
    let refused = with_room(Some(0)).err().expect("no room");

    // Assert
    let OpenError::NoRoomForCopy { needed, .. } = &refused else {
        panic!("{refused:?}");
    };
    let needed = *needed;
    assert!(needed >= ledger_size + ledger_size / 2, "{needed}");
    let message = refused.to_string();
    for phrase in [
        dir.path().to_str().expect("utf-8"),
        "no room to copy it aside",
        "usage is not being recorded",
        "free about 17 MB (the upgrade needs about 17 MB), then restart",
    ] {
        assert!(message.contains(phrase), "{phrase:?} in {message}");
    }
    assert!(with_room(Some(needed - 1)).is_err(), "one byte short");
    assert_eq!(entries_beside(dir.path(), "usage.db"), Vec::<String>::new());
    assert_eq!(user_version_of(&path), PREVIOUS);
    drop(with_room(Some(needed)).expect("exactly enough"));
    assert_eq!(bak_names(dir.path()).len(), 1);
}

#[test]
fn room_that_cannot_be_read_does_not_stop_the_upgrade() {
    let (dir, path) = temp_db_path();
    previous_ledger(&path);

    let opened = open_with(
        &path,
        &Attempt {
            free_room: &|_| None,
            ..Attempt::default()
        },
    );

    assert!(opened.is_ok());
    assert_eq!(bak_names(dir.path()).len(), 1);
}

#[test]
fn a_disk_that_fills_during_a_step_keeps_the_ledger_and_every_copy() {
    // Arrange: no covering index to drop and no free page inside the file, so
    // the step has to grow it.
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    Connection::open(&path)
        .expect("raw")
        .execute_batch("DROP INDEX idx_requests_agg; VACUUM")
        .expect("vacuum");
    let mut expected = older_copies(dir.path());
    let full = |stage, conn: &mut Connection| {
        if stage == Stage::Copied {
            conn.execute_batch("PRAGMA max_page_count = 1")?;
        }
        Ok(())
    };

    // Act
    let failed = open_with(
        &path,
        &Attempt {
            now: at(0),
            reached: &full,
            free_room: &|_| Some(20_000_000_000),
            ..Attempt::default()
        },
    );

    // Assert
    let error = failed.err().expect("the step must fail");
    assert!(
        matches!(error, OpenError::NoRoomForBuild { .. }),
        "{error:?}"
    );
    let message = error.to_string();
    for phrase in [
        "no room to build it",
        "usage is not being recorded",
        "make sure about 17 MB is free, then restart",
    ] {
        assert!(message.contains(phrase), "{phrase:?} in {message}");
    }
    assert_eq!(user_version_of(&path), PREVIOUS);
    expected.push(copy_name(PREVIOUS, "20261208T101500Z"));
    assert_eq!(bak_names(dir.path()), sorted(expected));
    drop(open_at(&path, at(60), no_prepare).expect("retry with room"));
    assert_eq!(
        bak_names(dir.path()),
        ["20261208T101500Z", "20261208T101600Z"].map(|stamp| copy_name(PREVIOUS, stamp))
    );
}

#[test]
fn a_version_that_moves_before_the_hold_decides_what_happens() {
    // Each row: (the version found under the hold, the copy made, opens).
    let cases: [(i64, Option<i64>, bool); 3] = [
        (SCHEMA_VERSION, None, true),
        (SCHEMA_VERSION + 1, None, false),
        (PREVIOUS - 1, Some(PREVIOUS - 1), true),
    ];
    for (moved_to, copied, opens) in cases {
        // Arrange
        let (dir, path) = temp_db_path();
        previous_ledger(&path);
        let move_version = |stage, _: &mut Connection| {
            if stage == Stage::Due {
                lower_to(&path, moved_to);
            }
            Ok(())
        };

        // Act
        let result = open_with(
            &path,
            &Attempt {
                now: at(0),
                reached: &move_version,
                ..Attempt::default()
            },
        );

        // Assert
        assert_eq!(result.is_ok(), opens, "{moved_to}");
        if let Err(error) = &result {
            assert!(
                matches!(error, OpenError::VersionTooNew { .. }),
                "{error:?}"
            );
        }
        let copies: Vec<String> = copied
            .map(|version| copy_name(version, "20261208T101500Z"))
            .into_iter()
            .collect();
        assert_eq!(bak_names(dir.path()), copies, "{moved_to}");
    }
}

#[test]
fn sizes_are_rounded_up_in_mb_and_tenths_of_a_gb() {
    for (bytes, shown) in [
        (1, "1 MB"),
        (999_000_001, "1000 MB"),
        (1_000_000_000, "1.0 GB"),
        (6_510_000_001, "6.6 GB"),
    ] {
        assert_eq!(shown_size(bytes), shown);
    }
}

#[tokio::test]
async fn a_writer_given_a_failed_open_does_not_open_the_ledger_again() {
    // Arrange
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let failed = open_with(
        &path,
        &Attempt {
            free_room: &|_| Some(0),
            ..Attempt::default()
        },
    );
    assert!(failed.is_err(), "premise");

    // Act
    let (handle, writer) = crate::UsageWriter::start_opened(failed, 4, 0);
    drop(handle);
    let losses = on_the_blocking_pool(move || drain_writer_with_losses(writer)).await;

    // Assert
    assert_eq!(
        losses,
        Losses {
            write_errors: 1,
            ..Losses::default()
        }
    );
    assert_eq!(user_version_of(&path), PREVIOUS);
    assert_eq!(bak_names(dir.path()), Vec::<String>::new());
}
