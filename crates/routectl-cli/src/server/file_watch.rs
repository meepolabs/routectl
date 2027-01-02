//! Filesystem-watch wiring for routectl's hot-reload path.
//!
//! Watches the parent directories of `config.toml` and
//! `credentials.json` (passed in as `WatchTarget`s), debounces fs
//! events via `notify-debouncer-full`, routes each delivered batch back
//! to the reload coordinator by exact-basename match against each
//! target, and emits at most one `ReloadRequest` per target per batch.
//! The debouncer expires each event on its own timestamp at a fixed
//! tick, so one burst of writes can arrive as more than one batch and
//! produce more than one request for the same target; reload is
//! idempotent (see below), so the extra request costs one re-read.
//!
//! Why parent directories: the writers go through the tempfile +
//! fsync + rename-into-place pattern (see
//! `crates/routectl-auth/src/oauth/file_io.rs`). Watching the target
//! file inode directly misses the swap because `rename` replaces the
//! inode under the watched path on Linux. Watching the parent dir +
//! filtering on `path.file_name() == target.file_name()` reliably
//! sees the final post-rename event -- including the first write
//! ever, since a not-yet-existent file's parent directory already
//! exists.
//!
//! Self-write filter: NONE. The store tells its own last write from other
//! changes by content, and that decides only whether refresh pauses end
//! (`OAuthStore::reload_after_file_event`). Reload is idempotent
//! (load -> parse -> write-lock-overwrite + Arc swap). At worst a self-triggered fs
//! event causes one redundant parse + Arc::store, which converges
//! atomically (a follow-up event arriving mid-handle is processed
//! after the first finishes). Counter / hash filters add race
//! surface for negligible savings and are intentionally omitted.

use std::path::PathBuf;
use std::time::Duration;

use notify::EventKind;
use notify_debouncer_full::DebouncedEvent;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// What the reload coordinator should re-read on the next event.
/// Variants mirror `WatchTarget`; the coordinator dispatches by
/// variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadRequest {
    /// Re-read + re-parse `config.toml`, validate, rebuild the
    /// `Router`, and atomically `ArcSwap` it into `AppState`.
    Config,
    /// `credentials.json` changed: re-read it into the in-memory
    /// `OAuthStore` cache. No Router rebuild required.
    Credentials,
    /// The same re-read on a `SIGHUP`, which ends every refresh pause
    /// whoever wrote the file last.
    CredentialsOnSignal,
}

/// A single file the watcher should track. The parent directory of
/// `path` is registered with the underlying notify backend; events
/// are routed back by matching `event_path.file_name()` against
/// `path.file_name()`.
#[derive(Debug, Clone)]
pub enum WatchTarget {
    /// `config.toml` -- emits `ReloadRequest::Config` on change.
    Config(PathBuf),
    /// `credentials.json` -- emits `ReloadRequest::Credentials` on
    /// change.
    Credentials(PathBuf),
}

impl WatchTarget {
    const fn path(&self) -> &PathBuf {
        match self {
            Self::Config(p) | Self::Credentials(p) => p,
        }
    }
}

/// Debounce timeout for `notify-debouncer-full`: an event is delivered
/// once it is at least this old, checked every quarter of it (the
/// default tick). The window is per event, not a quiet period over a
/// burst, so it does not guarantee one delivery per burst. A tempfile
/// renamed into place is the exception the writers rely on: the
/// debouncer moves the tempfile's queue onto the target, so the
/// target's reload-matching events leave in one batch, and the handler
/// dedupes per batch.
/// 250 ms keeps an interactive `routectl login` reflected in the
/// daemon within human time.
const DEBOUNCE_MS: u64 = 250;

/// Spawn the file-watch task. The returned `JoinHandle` resolves when
/// the watcher exits (shutdown signal or unrecoverable backend
/// failure). On any unrecoverable failure during setup, returns an
/// error and emits no `ReloadRequest`s.
///
/// `targets` may contain a mix of `WatchTarget::Config(_)` and
/// `WatchTarget::Credentials(_)`.
/// Empty `targets` is supported and produces a no-op watcher (the
/// spawned task immediately observes shutdown). This is the test path.
pub fn spawn_watcher(
    targets: Vec<WatchTarget>,
    tx: mpsc::Sender<ReloadRequest>,
    mut shutdown: watch::Receiver<()>,
) -> std::io::Result<JoinHandle<()>> {
    if targets.is_empty() {
        // No-op watcher: nothing to watch, but we still spawn so the
        // call site has a uniform JoinHandle to await.
        return Ok(tokio::spawn(async move {
            let _ = shutdown.changed().await;
        }));
    }

    // Channel: the debouncer's blocking handler pushes batches in;
    // the async task below drains them and routes by basename. We
    // use a tokio unbounded channel because the closure is invoked
    // from the debouncer's worker thread (not a tokio runtime
    // worker), and `UnboundedSender::send` is non-blocking and
    // safely callable from any thread.
    let (raw_tx, mut raw_rx) =
        mpsc::unbounded_channel::<Result<Vec<DebouncedEvent>, Vec<notify::Error>>>();

    let mut debouncer = notify_debouncer_full::new_debouncer(
        Duration::from_millis(DEBOUNCE_MS),
        None,
        move |res| {
            // Best-effort: if the receiver was dropped (shutdown
            // race), silently ignore. The async drain task is the
            // sole consumer.
            let _ = raw_tx.send(res);
        },
    )
    .map_err(|e| std::io::Error::other(format!("debouncer init: {e}")))?;

    // Watch each target's parent dir. Deduplicate parents so a
    // shared parent (the production case: both files under
    // `~/.config/routectl/`) registers exactly one notify watch.
    let mut watched_parents: std::collections::BTreeSet<PathBuf> =
        std::collections::BTreeSet::new();
    for target in &targets {
        let raw_path = target.path();
        // Canonicalize to resolve symlinks so the debouncer watches the
        // real inode's parent directory. If the file does not exist yet
        // (e.g. credentials.json before the first `routectl login`),
        // canonicalize fails; fall back to the textual path and emit a
        // one-line DEBUG breadcrumb (an absent target is the normal state
        // until the file is first written).
        let resolved = if let Ok(p) = std::fs::canonicalize(raw_path) {
            p
        } else {
            tracing::debug!(
                target = %raw_path.display(),
                "watch target canonicalize failed (file may not exist yet); \
                 using textual path to derive parent directory",
            );
            raw_path.clone()
        };
        let parent = if let Some(p) = resolved.parent() {
            p.to_path_buf()
        } else {
            tracing::warn!(
                target = %raw_path.display(),
                "watch target has no parent directory; skipping",
            );
            continue;
        };
        if !watched_parents.insert(parent.clone()) {
            continue;
        }
        if let Err(e) = debouncer.watch(&parent, notify::RecursiveMode::NonRecursive) {
            tracing::warn!(
                parent = %parent.display(),
                error = %e,
                "failed to install fs watch on parent directory; \
                 hot-reload via fs events will not fire for this target \
                 (SIGHUP remains as an escape hatch)",
            );
        }
    }

    let handle = tokio::spawn(async move {
        // Move the debouncer into the spawned task so its lifetime
        // ends when the task exits (shutdown). Dropping the
        // debouncer joins the inotify thread cleanly.
        let _debouncer = debouncer;
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    return;
                }
                received = raw_rx.recv() => {
                    let Some(batch) = received else {
                        // All senders dropped (debouncer
                        // teardown). Exit cleanly.
                        return;
                    };
                    process_batch(batch, &targets, &tx).await;
                    // Handle any other batches already queued. Each
                    // batch is deduplicated on its own, so two
                    // queued batches that both match a target still
                    // send two requests.
                    while let Ok(extra) = raw_rx.try_recv() {
                        process_batch(extra, &targets, &tx).await;
                    }
                }
            }
        }
    });

    Ok(handle)
}

/// Forward one batch result (Ok = events to process; Err = backend
/// errors) to the appropriate handler.
async fn process_batch(
    batch: Result<Vec<DebouncedEvent>, Vec<notify::Error>>,
    targets: &[WatchTarget],
    tx: &mpsc::Sender<ReloadRequest>,
) {
    match batch {
        Ok(events) => handle_event_batch(events, targets, tx).await,
        Err(errors) => {
            for e in errors {
                tracing::error!(
                    error = %e,
                    "fs watcher backend error; reload via fs events may be degraded \
                     (SIGHUP remains as an escape hatch)",
                );
            }
        }
    }
}

/// Filter a debounced batch to events that should trigger a reload,
/// route by exact-basename match against the watch targets, and emit
/// one `ReloadRequest` per matched target.
async fn handle_event_batch(
    events: Vec<DebouncedEvent>,
    targets: &[WatchTarget],
    tx: &mpsc::Sender<ReloadRequest>,
) {
    // Per-batch deduplication so a single tempfile + rename burst
    // produces exactly one `ReloadRequest` per target even if the
    // backend coalesced multiple kinds (Create + ModifyName::To)
    // into one batch.
    let mut emit_config = false;
    let mut emit_credentials = false;

    for ev in &events {
        if !is_reload_kind(&ev.kind) {
            continue;
        }
        for path in &ev.paths {
            for target in targets {
                if !basenames_match(path, target.path()) {
                    continue;
                }
                if matches!(ev.kind, EventKind::Remove(_)) {
                    if is_atomic_rewrite_remove(path, &events) {
                        // Atomic-rewrite editors (vim, Edit/Write
                        // tools, safe-save) issue Remove + Create for
                        // the same basename in rapid succession. The
                        // sibling Create/Modify is the load-bearing
                        // signal -- it triggers the reload -- so a
                        // WARN here would mislead an operator into
                        // thinking config or credentials were lost.
                        // Keep a DEBUG breadcrumb for triage.
                        tracing::debug!(
                            path = %path.display(),
                            "watched file removed but a sibling create/modify in the same \
                             debounced batch will trigger reload (atomic rewrite)",
                        );
                    } else {
                        tracing::warn!(
                            path = %path.display(),
                            "watched file was removed; keeping last known good in-memory state \
                             (will reload on next Create event)",
                        );
                    }
                    continue;
                }
                match target {
                    WatchTarget::Config(_) => emit_config = true,
                    WatchTarget::Credentials(_) => emit_credentials = true,
                }
            }
        }
    }

    if emit_config {
        send_reload(tx, ReloadRequest::Config).await;
    }
    if emit_credentials {
        send_reload(tx, ReloadRequest::Credentials).await;
    }
}

/// True if a Remove event for `remove_path` is part of an atomic
/// rewrite -- i.e. the same debounced batch contains a sibling
/// Create or Modify event with the same basename. In that case the
/// Remove is a transient artifact of a rename-into-place dance, and
/// the Create/Modify is what actually triggers the reload; surfacing
/// the Remove as a WARN would falsely imply config / credentials
/// were lost.
///
/// Basename comparison delegates to `basenames_match` so the two
/// spellings of "match by final path component" stay in lockstep
/// (one update site if semantics ever tighten -- case folding,
/// NFC/NFD, etc.).
fn is_atomic_rewrite_remove(remove_path: &std::path::Path, batch: &[DebouncedEvent]) -> bool {
    use notify::event::ModifyKind;
    batch.iter().any(|ev| {
        matches!(
            ev.kind,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_))
        ) && ev.paths.iter().any(|p| basenames_match(p, remove_path))
    })
}

/// Forward a reload request to the coordinator. A send error means the
/// coordinator's receiver was dropped (post-shutdown); we log at warn so
/// an operator notices a stuck pipeline rather than silently losing the
/// reload. `Sender::send` is async-suspending under back-pressure, so a
/// "channel full" case never surfaces here.
async fn send_reload(tx: &mpsc::Sender<ReloadRequest>, req: ReloadRequest) {
    if let Err(e) = tx.send(req.clone()).await {
        tracing::warn!(
            request = ?req,
            error = %e,
            "reload coordinator channel closed (receiver dropped); dropping reload request",
        );
    }
}

/// True if this event kind should map to a reload. Filters out
/// noisy kinds (`EventKind::Access`, `EventKind::Other`, and
/// `EventKind::Modify(Metadata(_))`) so a `cat credentials.json`
/// or a `chmod`/`touch`/`utimes` from another shell does not fire
/// a spurious reload.
const fn is_reload_kind(kind: &EventKind) -> bool {
    use notify::event::ModifyKind;
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_))
            | EventKind::Remove(_)
    )
}

/// Match by final path component. Both writers swap the inode under
/// the watched path via `rename`, so absolute-path equality is too
/// strict (the source path of the rename event may carry the
/// tempfile name); basename equality is the right granularity.
fn basenames_match(event_path: &std::path::Path, target_path: &std::path::Path) -> bool {
    match (event_path.file_name(), target_path.file_name()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_testkit::{CapturedEvent, capture_events};
    use std::time::Duration as StdDuration;
    use tempfile::tempdir;

    /// Delay between arming the watcher and mutating its target. It is
    /// not what makes the watch live: on Linux, `debouncer.watch()`
    /// returns only after notify's event-loop thread has added the
    /// inotify watch, and the kernel queues events from then on. 100 ms
    /// is below the debounce timeout (`DEBOUNCE_MS = 250`) so it does
    /// not noticeably extend the runtime of negative-path tests.
    const SETTLE_MS: u64 = 100;

    /// Wait for at most `max_wait` for a single ReloadRequest to
    /// arrive on `rx`. Returns `None` on timeout.
    async fn wait_for_one(
        rx: &mut mpsc::Receiver<ReloadRequest>,
        max_wait: StdDuration,
    ) -> Option<ReloadRequest> {
        tokio::time::timeout(max_wait, rx.recv())
            .await
            .ok()
            .flatten()
    }

    /// Drain everything sitting on `rx` for up to `quiet_window`. Used
    /// to assert "no further events arrived" after a positive case.
    async fn drain_quiet_window(
        rx: &mut mpsc::Receiver<ReloadRequest>,
        quiet_window: StdDuration,
    ) -> Vec<ReloadRequest> {
        let mut out = Vec::new();
        let deadline = tokio::time::Instant::now() + quiet_window;
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline - tokio::time::Instant::now();
            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Some(ev)) => out.push(ev),
                _ => break,
            }
        }
        out
    }

    /// Write `contents` to a tempfile in `target`'s directory and rename
    /// it onto `target`, the pattern of
    /// `routectl_auth::atomic_write::write_0600_atomic`.
    fn rename_into_place(target: &std::path::Path, contents: &[u8]) {
        let tmp = tempfile::Builder::new()
            .prefix(".rename.tmp.")
            .tempfile_in(target.parent().expect("target has a parent"))
            .unwrap();
        std::fs::write(tmp.path(), contents).unwrap();
        tmp.persist(target).unwrap();
    }

    #[tokio::test]
    async fn writing_watched_file_emits_reload_request() {
        // Arrange
        let dir = tempdir().unwrap();
        let target = dir.path().join("config.toml");
        std::fs::write(&target, b"# initial\n").unwrap();

        let (tx, mut rx) = mpsc::channel::<ReloadRequest>(8);
        let (_shutdown_tx, shutdown_rx) = watch::channel(());
        let _handle =
            spawn_watcher(vec![WatchTarget::Config(target.clone())], tx, shutdown_rx).unwrap();

        // Settle the initial watcher arming before mutating.
        tokio::time::sleep(StdDuration::from_millis(SETTLE_MS)).await;

        // Act
        std::fs::write(&target, b"# modified\n").unwrap();

        // Assert: at least one Config request arrives within the
        // debounce + polling slack window. Allow up to 3s on
        // platforms where the inotify queue is slow to wake.
        let got = wait_for_one(&mut rx, StdDuration::from_secs(3)).await;
        assert_eq!(got, Some(ReloadRequest::Config));
    }

    #[tokio::test]
    async fn writing_sibling_file_does_not_emit_reload_request() {
        // Arrange: watch config.toml under tempdir, then write a
        // SIBLING file (different basename) under the same parent.
        // Basename routing must drop the event.
        let dir = tempdir().unwrap();
        let target = dir.path().join("config.toml");
        let sibling = dir.path().join("notes.txt");
        std::fs::write(&target, b"# initial\n").unwrap();

        let (tx, mut rx) = mpsc::channel::<ReloadRequest>(8);
        let (_shutdown_tx, shutdown_rx) = watch::channel(());
        let _handle =
            spawn_watcher(vec![WatchTarget::Config(target.clone())], tx, shutdown_rx).unwrap();

        tokio::time::sleep(StdDuration::from_millis(SETTLE_MS)).await;

        // Act: write only to the sibling.
        std::fs::write(&sibling, b"hello\n").unwrap();

        // Assert: no ReloadRequest arrives within a full debounce +
        // polling window.
        let observed = drain_quiet_window(&mut rx, StdDuration::from_millis(800)).await;
        assert!(
            observed.is_empty(),
            "expected no reload requests for sibling-file write, got {observed:?}",
        );
    }

    #[tokio::test]
    async fn config_write_burst_delivers_only_config_requests() {
        // Arrange: watch both targets in one directory so a burst on
        // config.toml that were routed to the wrong target would show
        // up as a Credentials request.
        let dir = tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let credentials = dir.path().join("credentials.json");
        std::fs::write(&config, b"# initial\n").unwrap();
        std::fs::write(&credentials, b"{}").unwrap();

        let (tx, mut rx) = mpsc::channel::<ReloadRequest>(16);
        let (_shutdown_tx, shutdown_rx) = watch::channel(());
        let _handle = spawn_watcher(
            vec![
                WatchTarget::Config(config.clone()),
                WatchTarget::Credentials(credentials.clone()),
            ],
            tx,
            shutdown_rx,
        )
        .unwrap();

        // Readiness through the real path: a credentials.json update must
        // come back as Credentials before the burst starts. It is renamed
        // into place rather than written: a plain write over a non-empty
        // file can surface as two data events (truncate, then write), and
        // two data events can expire in different debouncer ticks and send
        // a second Credentials after this point. A rename delivers every
        // reload-matching event for the target in one batch (see
        // rename_into_place_emits_one_reload), so this one Credentials is
        // the readiness update's only request, and any later Credentials
        // fails the routing assertion below instead of passing as setup
        // traffic.
        rename_into_place(&credentials, br#"{"ready":true}"#);
        let ready = wait_for_one(&mut rx, StdDuration::from_secs(3)).await;
        assert_eq!(
            ready,
            Some(ReloadRequest::Credentials),
            "readiness update must be delivered before the burst",
        );
        assert!(
            matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
            "readiness update must not have queued a second request",
        );

        // Act
        std::fs::write(&config, b"# v1\n").unwrap();
        std::fs::write(&config, b"# v2\n").unwrap();
        std::fs::write(&config, b"# v3\n").unwrap();

        // Assert: at least one Config arrives, and nothing but Config.
        // The count is not pinned: the handler dedupes per delivered
        // batch, and a burst can be split across batches. Only the two
        // watched basenames can produce a request, and nothing touches
        // credentials.json after the readiness update, so a Credentials
        // here means misrouting or a second readiness request.
        let first = wait_for_one(&mut rx, StdDuration::from_secs(3)).await;
        assert_eq!(first, Some(ReloadRequest::Config));
        let rest = drain_quiet_window(&mut rx, StdDuration::from_millis(500)).await;
        assert!(
            rest.iter().all(|r| *r == ReloadRequest::Config),
            "a config.toml burst must only produce Config requests; got {rest:?}",
        );
    }

    #[tokio::test]
    async fn rename_into_place_emits_one_reload() {
        // Arrange: mirror oauth/file_io.rs's write pattern: write a
        // tempfile in the same parent dir, persist (rename) onto
        // the watched basename. The watcher must see the final
        // post-rename state and emit exactly one ReloadRequest
        // even though the temp path is also under the watched
        // parent. Exactly one holds across batches here, unlike a
        // burst of plain writes, because every reload-matching event
        // for the target is delivered in one batch and the handler
        // dedupes per batch. At the rename the debouncer moves the
        // tempfile's queue onto the target. While the tempfile's
        // Create is still queued, data writes after it are dropped and
        // the Create is the only matching event. If the Create has
        // already expired, the rename event goes to the front of the
        // target's queue, ahead of any retained data write; events
        // expire front first, so those behind it leave in the same
        // batch. Retargeted Access events are filtered by the handler.
        // This assumes Linux inotify delivers the rename pair in order
        // without overflow and nothing else touches the target during
        // the test.
        let dir = tempdir().unwrap();
        let target = dir.path().join("credentials.json");
        std::fs::write(&target, b"{}").unwrap();

        let (tx, mut rx) = mpsc::channel::<ReloadRequest>(8);
        let (_shutdown_tx, shutdown_rx) = watch::channel(());
        let _handle = spawn_watcher(
            vec![WatchTarget::Credentials(target.clone())],
            tx,
            shutdown_rx,
        )
        .unwrap();

        tokio::time::sleep(StdDuration::from_millis(SETTLE_MS)).await;

        // Act
        rename_into_place(&target, br#"{"schema_version":1,"providers":{}}"#);

        // Assert: exactly one ReloadRequest::Credentials arrives.
        let first = wait_for_one(&mut rx, StdDuration::from_secs(3)).await;
        assert_eq!(first, Some(ReloadRequest::Credentials));
        let extras = drain_quiet_window(&mut rx, StdDuration::from_millis(500)).await;
        assert!(
            extras.is_empty(),
            "rename-into-place should emit exactly one reload; saw extras: {extras:?}",
        );
    }

    /// Build a `DebouncedEvent` for the suppression-decision tests.
    /// The `time` field is irrelevant to the decision; we use a
    /// single shared `Instant` so the events are minimally distinct
    /// from production batches.
    fn make_event(kind: EventKind, path: &std::path::Path) -> DebouncedEvent {
        DebouncedEvent::new(
            notify::Event::new(kind).add_path(path.to_path_buf()),
            std::time::Instant::now(),
        )
    }

    #[test]
    fn paired_remove_and_create_same_basename_is_atomic_rewrite() {
        // Arrange: simulate an atomic-rewrite editor (vim, Edit/Write
        // tool, safe-save) that issues Remove + Create for the same
        // basename within a single debounce window. Production paths
        // are absolute under a parent dir; tempfile sources may carry
        // a different prefix but the final path equals target.
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let target = dir.join("config.toml");
        let batch = vec![
            make_event(EventKind::Remove(notify::event::RemoveKind::File), &target),
            make_event(EventKind::Create(notify::event::CreateKind::File), &target),
        ];

        // Assert: suppression decision says "this is an atomic
        // rewrite, do not WARN".
        assert!(
            is_atomic_rewrite_remove(&target, &batch),
            "Remove paired with Create on same basename should be classified as atomic rewrite",
        );
    }

    #[test]
    fn paired_remove_and_modify_same_basename_is_atomic_rewrite() {
        // Some editors emit Remove + Modify (rather than Create) for
        // the rename-into-place pattern. Suppression rule must cover
        // both Create and Modify.
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let target = dir.join("credentials.json");
        let batch = vec![
            make_event(EventKind::Remove(notify::event::RemoveKind::File), &target),
            make_event(
                EventKind::Modify(notify::event::ModifyKind::Name(
                    notify::event::RenameMode::To,
                )),
                &target,
            ),
        ];

        assert!(
            is_atomic_rewrite_remove(&target, &batch),
            "Remove paired with Modify on same basename should be classified as atomic rewrite",
        );
    }

    #[test]
    fn lone_remove_is_not_atomic_rewrite() {
        // Arrange: genuine deletion -- only a Remove event in the
        // batch, no sibling Create/Modify with the same basename.
        // This case must surface as a WARN so an operator who
        // accidentally deleted credentials.json sees the alert.
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let target = dir.join("config.toml");
        let batch = vec![make_event(
            EventKind::Remove(notify::event::RemoveKind::File),
            &target,
        )];

        assert!(
            !is_atomic_rewrite_remove(&target, &batch),
            "lone Remove with no sibling Create/Modify must NOT be suppressed (genuine deletion)",
        );
    }

    #[test]
    fn remove_with_different_basename_create_is_not_atomic_rewrite() {
        // Arrange: a Remove of config.toml co-existing with a Create
        // of an unrelated sibling under the same parent. Basename
        // disambiguates -- the Create does not pair with the Remove.
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let removed = dir.join("config.toml");
        let other_create = dir.join("notes.txt");
        let batch = vec![
            make_event(EventKind::Remove(notify::event::RemoveKind::File), &removed),
            make_event(
                EventKind::Create(notify::event::CreateKind::File),
                &other_create,
            ),
        ];

        assert!(
            !is_atomic_rewrite_remove(&removed, &batch),
            "Create on a different basename must not pair with Remove on config.toml",
        );
    }

    /// Drive `handle_event_batch` directly with a fabricated batch and
    /// return the captured tracing events. Pinned to a current_thread
    /// runtime so the thread-local subscriber installed by
    /// `routectl_testkit::capture_events` applies for every poll of the
    /// future.
    fn drive_handle_event_batch(
        batch: Vec<DebouncedEvent>,
        targets: Vec<WatchTarget>,
    ) -> Vec<CapturedEvent> {
        drive_handle_event_batch_keeping_requests(batch, targets).0
    }

    /// Like `drive_handle_event_batch`, but also returns every
    /// `ReloadRequest` the batch sent, in send order. The channel is
    /// sized well above any fabricated batch so a handler that sends
    /// once per matching event still completes instead of blocking.
    fn drive_handle_event_batch_keeping_requests(
        batch: Vec<DebouncedEvent>,
        targets: Vec<WatchTarget>,
    ) -> (Vec<CapturedEvent>, Vec<ReloadRequest>) {
        let (tx, mut rx) = mpsc::channel::<ReloadRequest>(64);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current_thread runtime");
        let events = capture_events(|| {
            rt.block_on(handle_event_batch(batch, &targets, &tx));
        });
        drop(tx);
        let mut requests = Vec::new();
        while let Ok(req) = rx.try_recv() {
            requests.push(req);
        }
        (events, requests)
    }

    /// Synthetic handler input: reload-matching event kinds repeated for
    /// one basename. A real debounced batch was not observed to carry
    /// more than one data event per path; this batch stresses the
    /// handler's per-batch dedupe, not the debouncer.
    fn repeated_matching_events(path: &std::path::Path) -> Vec<DebouncedEvent> {
        use notify::event::{CreateKind, DataChange, ModifyKind, RenameMode};
        vec![
            make_event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), path),
            make_event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), path),
            make_event(EventKind::Create(CreateKind::File), path),
            make_event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), path),
            make_event(EventKind::Modify(ModifyKind::Name(RenameMode::To)), path),
        ]
    }

    /// Events that share the watched directory but must never map to a
    /// reload: close-after-write and metadata changes on both watched
    /// basenames, and data writes to sibling basenames (including a
    /// tempfile name that embeds a watched basename).
    fn noise_events(
        config: &std::path::Path,
        credentials: &std::path::Path,
    ) -> Vec<DebouncedEvent> {
        use notify::event::{AccessKind, AccessMode, DataChange, MetadataKind, ModifyKind};
        let dir = config.parent().expect("fixture path has a parent");
        vec![
            make_event(
                EventKind::Access(AccessKind::Close(AccessMode::Write)),
                config,
            ),
            make_event(
                EventKind::Access(AccessKind::Close(AccessMode::Write)),
                credentials,
            ),
            make_event(
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::Permissions)),
                config,
            ),
            make_event(
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::WriteTime)),
                credentials,
            ),
            make_event(
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                &dir.join("notes.txt"),
            ),
            make_event(
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                &dir.join(".config.toml.tmp.x1"),
            ),
            make_event(
                EventKind::Create(notify::event::CreateKind::File),
                &dir.join(".credentials.json.routectl.tmp.aZ09bY"),
            ),
        ]
    }

    #[test]
    fn one_batch_sends_at_most_one_request_per_matched_kind() {
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let config = dir.join("config.toml");
        let credentials = dir.join("credentials.json");
        let config_burst = repeated_matching_events(&config);
        let credentials_burst = repeated_matching_events(&credentials);
        let noise = noise_events(&config, &credentials);

        let cases: Vec<(&str, Vec<DebouncedEvent>, Vec<ReloadRequest>)> = vec![
            (
                "repeated config events with noise",
                [noise.clone(), config_burst.clone()].concat(),
                vec![ReloadRequest::Config],
            ),
            (
                "repeated credentials events with noise",
                [credentials_burst.clone(), noise.clone()].concat(),
                vec![ReloadRequest::Credentials],
            ),
            (
                "repeated config and credentials events interleaved with noise",
                [
                    credentials_burst.clone(),
                    noise.clone(),
                    config_burst,
                    credentials_burst,
                ]
                .concat(),
                vec![ReloadRequest::Config, ReloadRequest::Credentials],
            ),
            ("noise only", noise, vec![]),
        ];

        for (name, batch, expected) in cases {
            // Arrange
            let targets = vec![
                WatchTarget::Config(config.clone()),
                WatchTarget::Credentials(credentials.clone()),
            ];

            // Act
            let (_, requests) = drive_handle_event_batch_keeping_requests(batch, targets);

            // Assert
            assert_eq!(requests, expected, "case: {name}");
        }
    }

    #[test]
    fn paired_remove_and_create_emits_debug_breadcrumb_not_warn() {
        // Arrange: an atomic-rewrite batch (Remove + Create on the same
        // basename within one debounce window). The WARN-suppression
        // fix lives at handle_event_batch's call site; this test pins
        // the actual user-visible dispatch (no WARN, one DEBUG) so a
        // future regression that inverts the suppression condition
        // would fail here -- not just on the helper's unit tests.
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let target = dir.join("config.toml");
        let batch = vec![
            make_event(EventKind::Remove(notify::event::RemoveKind::File), &target),
            make_event(EventKind::Create(notify::event::CreateKind::File), &target),
        ];
        let targets = vec![WatchTarget::Config(target)];

        // Act
        let events = drive_handle_event_batch(batch, targets);

        // Assert: no WARN with the lone-Remove wording fires.
        let warns: Vec<&CapturedEvent> = events
            .iter()
            .filter(|e| e.level == tracing::Level::WARN)
            .collect();
        assert!(
            warns.is_empty(),
            "expected no WARN-level events under atomic-rewrite suppression, got {warns:?}",
        );

        // Assert: exactly one DEBUG breadcrumb fires for the suppressed
        // Remove. Match on the unique "atomic rewrite" tail of the
        // breadcrumb wording so a wording tweak elsewhere does not
        // nullify the assertion silently.
        let debug_breadcrumbs: Vec<&CapturedEvent> = events
            .iter()
            .filter(|e| e.level == tracing::Level::DEBUG && e.message.contains("atomic rewrite"))
            .collect();
        assert_eq!(
            debug_breadcrumbs.len(),
            1,
            "expected exactly one DEBUG 'atomic rewrite' breadcrumb, got {debug_breadcrumbs:?}",
        );
    }

    #[test]
    fn lone_remove_emits_warn_with_existing_wording() {
        // Arrange: a genuine deletion -- only a Remove event in the
        // batch, no sibling Create/Modify. The original WARN must
        // still fire so an operator who accidentally deleted
        // credentials.json sees the alert.
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let target = dir.join("config.toml");
        let batch = vec![make_event(
            EventKind::Remove(notify::event::RemoveKind::File),
            &target,
        )];
        let targets = vec![WatchTarget::Config(target)];

        // Act
        let events = drive_handle_event_batch(batch, targets);

        // Assert: exactly one WARN fires with the exact wording shipped
        // by the post-fix code at handle_event_batch's WARN branch.
        // String-equality on the full message catches both wording
        // drift and accidental level downgrades (e.g. WARN -> INFO).
        let expected_warn = "watched file was removed; keeping last known good in-memory state \
                             (will reload on next Create event)";
        let warns: Vec<&CapturedEvent> = events
            .iter()
            .filter(|e| e.level == tracing::Level::WARN)
            .collect();
        assert_eq!(
            warns.len(),
            1,
            "expected exactly one WARN for lone Remove, got {warns:?}",
        );
        assert_eq!(
            warns[0].message, expected_warn,
            "WARN wording for lone Remove changed; if intentional, update the test \
             alongside the production string. Got: {:?}",
            warns[0].message,
        );
    }

    // --- Finding #4: metadata events must not trigger reloads ---------

    #[test]
    fn is_reload_kind_passes_data_writes_and_creates() {
        // Arrange + Assert: the kinds that SHOULD trigger a reload pass
        // the filter. This pins the positive side of the tightened gate.
        let allowed: &[EventKind] = &[
            EventKind::Create(notify::event::CreateKind::File),
            EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Content,
            )),
            EventKind::Modify(notify::event::ModifyKind::Name(
                notify::event::RenameMode::To,
            )),
            EventKind::Remove(notify::event::RemoveKind::File),
        ];
        for kind in allowed {
            assert!(
                is_reload_kind(kind),
                "is_reload_kind should return true for {kind:?} but returned false",
            );
        }
    }

    #[test]
    fn is_reload_kind_excludes_metadata_events() {
        // Arrange + Assert: chmod / touch / utimes / access events must
        // NOT pass the filter. Before the fix, Modify(Metadata(_)) fell
        // through the broad `Modify(_)` arm.
        let blocked: &[EventKind] = &[
            EventKind::Modify(notify::event::ModifyKind::Metadata(
                notify::event::MetadataKind::Permissions,
            )),
            EventKind::Modify(notify::event::ModifyKind::Metadata(
                notify::event::MetadataKind::WriteTime,
            )),
            EventKind::Modify(notify::event::ModifyKind::Metadata(
                notify::event::MetadataKind::AccessTime,
            )),
            EventKind::Access(notify::event::AccessKind::Read),
            EventKind::Access(notify::event::AccessKind::Open(
                notify::event::AccessMode::Read,
            )),
        ];
        for kind in blocked {
            assert!(
                !is_reload_kind(kind),
                "is_reload_kind should return false for {kind:?} but returned true",
            );
        }
    }

    #[test]
    fn metadata_event_does_not_trigger_reload() {
        // Arrange: a single Metadata(Permissions) event -- the exact
        // kind emitted by `chmod 600 config.toml`. Before the fix this
        // caused a spurious reload; now it must produce zero
        // ReloadRequest sends.
        let dir = std::path::PathBuf::from("/tmp/routectl-test");
        let target = dir.join("config.toml");
        let batch = vec![make_event(
            EventKind::Modify(notify::event::ModifyKind::Metadata(
                notify::event::MetadataKind::Permissions,
            )),
            &target,
        )];
        let targets = vec![WatchTarget::Config(target)];

        // Act
        let events = drive_handle_event_batch(batch, targets);

        // Assert: no WARN and no INFO (the reload branch emits no
        // events for silently-dropped kinds). Any event at all here
        // means the filter did not engage.
        let reload_events: Vec<&CapturedEvent> = events
            .iter()
            .filter(|e| {
                // The reload path emits a DEBUG breadcrumb with the
                // target path when it dispatches. Match on any message
                // referencing config.toml to catch false positives.
                e.message.contains("config.toml") || e.message.to_lowercase().contains("reload")
            })
            .collect();
        assert!(
            reload_events.is_empty(),
            "metadata-only event must not emit any reload-related log entries; \
             got {reload_events:?}",
        );
    }

    // --- Finding #3: symlinked config paths must fire reloads ----------

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_config_path_fires_reload() {
        // Arrange: real file under one tempdir; symlink under another
        // dir points to the real file. `spawn_watcher` receives the
        // symlink path. Canonicalize inside `spawn_watcher` must resolve
        // to the real file's parent dir so the inotify watch fires when
        // the real file is written.
        let real_dir = tempdir().unwrap();
        let real_file = real_dir.path().join("config.toml");
        std::fs::write(&real_file, b"# initial\n").unwrap();

        let link_dir = tempdir().unwrap();
        let link_path = link_dir.path().join("config.toml");
        std::os::unix::fs::symlink(&real_file, &link_path).unwrap();

        let (tx, mut rx) = mpsc::channel::<ReloadRequest>(8);
        let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(());
        let _handle = spawn_watcher(
            vec![WatchTarget::Config(link_path.clone())],
            tx,
            shutdown_rx,
        )
        .unwrap();

        tokio::time::sleep(StdDuration::from_millis(SETTLE_MS)).await;

        // Act: write to the real file (NOT through the symlink). The
        // inotify watch on the real dir should fire.
        std::fs::write(&real_file, b"# changed via real path\n").unwrap();

        // Assert: a Config reload request arrives within the debounce
        // + polling slack window.
        let got = wait_for_one(&mut rx, StdDuration::from_secs(3)).await;
        assert_eq!(
            got,
            Some(ReloadRequest::Config),
            "writing to the real file behind a symlink must fire a Config reload",
        );
    }
}
