//! `TCP_NODELAY` for the connections this process relays streams over.

use tokio::net::TcpStream;

/// Send each write on `stream` at once. By default the kernel holds a small
/// write back until the peer acknowledges the one before it, and a peer may
/// delay that acknowledgement by about 40 ms.
///
/// The connection works without the option, so a failure is only logged.
pub fn send_at_once(stream: &TcpStream) {
    if let Err(error) = stream.set_nodelay(true) {
        tracing::debug!(%error, "could not set TCP_NODELAY on a connection");
    }
}
