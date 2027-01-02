//! A loopback port number for a server that a test starts later and that
//! binds the number itself.

use std::net::{Ipv4Addr, SocketAddr};

use tokio::net::TcpSocket;

/// Whether a reserved port stays bound after [`reserve_port`] returns.
const HOLDS_PORT: bool = cfg!(target_os = "linux");

/// A loopback port the OS chose, for a server started later to bind by
/// number.
///
/// On Linux the port stays reserved until this process ends: a bound socket
/// that never listens keeps it, so the OS hands the number to no other
/// socket, neither one that binds port 0 nor one that connects. A server
/// that sets `SO_REUSEADDR`, as the standard library's and tokio's listeners
/// do there, can still bind it, and until one listens a connection to it is
/// refused. A process this one starts does not inherit the socket.
///
/// On every other system the port is released before this returns, so another
/// process can take it before the server binds it.
///
/// # Panics
///
/// When no loopback port can be bound.
pub fn reserve_port() -> u16 {
    let socket = bound_socket();
    let port = port_of(&socket);
    if HOLDS_PORT {
        std::mem::forget(socket);
    }
    port
}

fn bound_socket() -> TcpSocket {
    let socket = TcpSocket::new_v4().expect("open a TCP socket");
    if HOLDS_PORT {
        socket.set_reuseaddr(true).expect("set SO_REUSEADDR");
    }
    socket
        .bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("bind an ephemeral loopback port");
    socket
}

fn port_of(socket: &TcpSocket) -> u16 {
    socket.local_addr().expect("bound address").port()
}

#[cfg(all(test, target_os = "linux"))]
#[path = "reserved_port_tests.rs"]
mod tests;
