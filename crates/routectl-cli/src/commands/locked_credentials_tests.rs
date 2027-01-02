//! What the login commands tell their user while another process keeps the
//! credentials file locked.

use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use tracing_subscriber::EnvFilter;

use super::*;
use crate::commands::refresh::refresh_with;
use crate::log_sink::{Clock, DEFAULT_DIRECTIVE, subscriber};

/// The limit of one attempt in these tests.
const LIMIT: Duration = Duration::from_millis(50);

struct Rig {
    store: OAuthStore,
    creds: PathBuf,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("credentials.json");
        let doc = serde_json::json!({"schema_version": 1, "providers": {"anthropic": {
            "access_token": "seeded-access", "refresh_token": "seeded-refresh",
            "token_type": "Bearer", "expires_at_unix": 1, "scopes": [],
            "account": {"email": null, "account_id": null}, "obtained_at_unix": 0
        }}});
        std::fs::write(&creds, doc.to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let flow = ScriptedRefreshFlow::new(ScriptedRefresh::Mint("minted".into()));
        let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, Arc::new(flow))
            .await
            .unwrap();
        store.set_lock_wait_for_tests(LIMIT);
        Self {
            store,
            creds,
            _dir: dir,
        }
    }

    fn hold_lock(&self) -> File {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.creds.with_file_name("credentials.json.lock"))
            .unwrap();
        lock.lock().unwrap();
        lock
    }
}

#[tokio::test]
async fn a_logout_that_meets_the_lock_says_so_and_to_try_again() {
    let rig = Rig::new().await;
    let _held = rig.hold_lock();

    let failed = logout_with(&rig.store, "anthropic", None).await;

    assert_eq!(
        failed.unwrap_err().to_string(),
        "auth: the credentials file is locked by another routectl process; try again"
    );
}

/// The output of the production log sink at its default level, which a
/// command writes to stderr.
#[derive(Clone, Default)]
struct Terminal(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Terminal {
    fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(text);
        Ok(text.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_refresh_that_waits_for_the_lock_says_so_in_the_terminal_and_succeeds() {
    // Arrange
    let rig = Rig::new().await;
    let held = rig.hold_lock();
    let terminal = Terminal::default();
    let writer = terminal.clone();
    let filter = EnvFilter::new(DEFAULT_DIRECTIVE);
    let _sink = tracing::subscriber::set_default(subscriber(
        filter,
        move || writer.clone(),
        false,
        Clock::Off,
    ));

    // Act
    let (refreshed, ()) = tokio::join!(refresh_with(&rig.store, "anthropic", None, None), async {
        tokio::time::sleep(LIMIT * 4).await;
        drop(held);
    });

    // Assert
    refreshed.unwrap();
    let shown = String::from_utf8(terminal.0.lock().unwrap().clone()).unwrap();
    let line = "renewed login is waiting to be saved; the credentials file is locked by another \
                routectl process";
    assert_eq!(shown.matches(line).count(), 1, "{shown}");
}
