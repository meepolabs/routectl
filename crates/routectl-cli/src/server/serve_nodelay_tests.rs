//! The main listener sends each part of a reply at once: `TCP_NODELAY` is on
//! for the connection its own accept loop accepted.

use axum::extract::Request;
use axum::http::StatusCode;
use axum::http::header::{CONNECTION, UPGRADE};
use hyper_util::rt::TokioIo;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

use super::*;

/// The route upgrades its connection, which hands back the accepted socket.
#[tokio::test]
async fn an_accepted_connection_has_tcp_nodelay() {
    // Arrange
    let (hand_over, mut accepted) = mpsc::unbounded_channel();
    let upgrade = axum::routing::get(move |request: Request| async move {
        tokio::spawn(async move {
            let upgraded = hyper::upgrade::on(request).await.unwrap();
            let parts =
                hyper_util::server::conn::auto::upgrade::downcast::<TokioIo<TcpStream>>(upgraded)
                    .unwrap();
            hand_over.send(parts.io.into_inner()).unwrap();
        });
        (
            StatusCode::SWITCHING_PROTOCOLS,
            [(CONNECTION, "upgrade"), (UPGRADE, "test")],
        )
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (_running, stopped) = oneshot::channel::<()>();
    let app = AxumRouter::new().route("/", upgrade);
    tokio::spawn(serve_with_bounded_drain(listener, app, None, async {
        let _ = stopped.await;
    }));

    // Act
    let mut client = TcpStream::connect(address).await.unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nhost: test\r\nconnection: upgrade\r\nupgrade: test\r\n\r\n")
        .await
        .unwrap();
    let accepted = accepted.recv().await.unwrap();

    // Assert
    assert_eq!(
        accepted.peer_addr().unwrap(),
        client.local_addr().unwrap(),
        "the socket read is the accepted end of this client's connection"
    );
    assert!(accepted.nodelay().unwrap());
}
