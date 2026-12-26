//! How the lines about a blind tunnel show the host of the CONNECT request.
//! Every event at every level is captured.

use std::time::Duration;

use routectl_testkit::{CapturedEvent, with_capture};
use tokio::net::TcpSocket;

use super::*;

const MARK: &str = "PLANTEDMARK";
const DEADLINE: Duration = Duration::from_secs(30);

/// The status line's start for `CONNECT <authority>` sent to a proxy of its
/// own.
async fn connect_status(authority: &str) -> String {
    let cert_dir = tempfile::tempdir().unwrap();
    let acceptor = ca::load_or_create(cert_dir.path(), MITM_HOST).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let unused = Url::parse("http://127.0.0.1:1").unwrap();
    let ctx = MitmCtx::for_tests(unused.clone(), unused);
    let (_shutdown, shutdown_rx) = watch::channel(());
    tokio::spawn(run_listener(listener, acceptor, ctx, shutdown_rx));

    let mut client = TcpStream::connect(addr).await.unwrap();
    client
        .write_all(format!("CONNECT {authority} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut status = [0u8; 12];
    tokio::time::timeout(DEADLINE, client.read_exact(&mut status))
        .await
        .expect("the proxy answers")
        .unwrap();
    String::from_utf8_lossy(&status).into_owned()
}

/// The host on the one captured line with `message`, once nothing captured
/// holds the mark.
#[track_caller]
fn logged_host<'a>(events: &'a [CapturedEvent], level: tracing::Level, message: &str) -> &'a str {
    let lines: Vec<&CapturedEvent> = events.iter().filter(|e| e.message == message).collect();
    assert_eq!(lines.len(), 1, "{events:#?}");
    assert_eq!(lines[0].level, level);
    assert!(!format!("{events:?}").contains(MARK), "{events:#?}");
    lines[0].field("host").expect("the line names the host")
}

#[tokio::test]
async fn an_unreachable_tunnel_target_is_logged_by_what_follows_the_last_at_sign() {
    // Bound and never listening: every dial is refused.
    let refuses = TcpSocket::new_v4().unwrap();
    refuses.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let refused_port = refuses.local_addr().unwrap().port();
    // Listening: a dial of the shown host alone would be answered with 200.
    let listens = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live_port = listens.local_addr().unwrap().port();
    let long = "a".repeat(400);
    let rows = [
        ("127.0.0.1".to_string(), refused_port, "127.0.0.1"),
        (format!("{MARK}:{MARK}@127.0.0.1"), live_port, "127.0.0.1"),
        (format!("{MARK}@{MARK}@127.0.0.1"), live_port, "127.0.0.1"),
        (
            format!("{MARK}@na\u{202e}\u{1b}me.invalid"),
            live_port,
            "na??me.invalid",
        ),
        (format!("{MARK}@{long}"), live_port, &long[..256]),
    ];
    for (host, port, shown) in rows {
        // Act
        let (status, events) = with_capture(connect_status(&format!("{host}:{port}"))).await;

        // Assert
        assert_eq!(status, "HTTP/1.1 502", "{host}");
        let logged = logged_host(
            &events,
            tracing::Level::WARN,
            "blind-tunnel target unreachable",
        );
        assert_eq!(logged, shown);
    }
}

/// Handed its connections directly: no name with an `@` in it resolves, so the
/// listener never opens a tunnel to one.
#[tokio::test]
async fn a_broken_tunnel_is_logged_by_what_follows_the_last_at_sign() {
    // Arrange: a client that resets its connection.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let client = TcpStream::connect(addr).await.unwrap();
    let (from_client, _) = listener.accept().await.unwrap();
    let to_target = TcpStream::connect(addr).await.unwrap();
    let (_target, _) = listener.accept().await.unwrap();
    client.set_zero_linger().unwrap();
    drop(client);
    let permit = Arc::new(Semaphore::new(1)).acquire_owned().await.unwrap();

    // Act
    let tunnel = run_blind_tunnel(
        from_client,
        to_target,
        format!("{MARK}:{MARK}@name.invalid"),
        443,
        Arc::new(ProxyMetrics::new()),
        permit,
    );
    let (ended, events) = with_capture(tokio::time::timeout(DEADLINE, tunnel)).await;

    // Assert
    ended.expect("the reset ends the tunnel");
    let logged = logged_host(
        &events,
        tracing::Level::DEBUG,
        "blind tunnel ended with an I/O error",
    );
    assert_eq!(logged, "name.invalid");
}
