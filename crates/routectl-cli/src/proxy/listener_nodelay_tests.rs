//! Both sockets the proxy holds for a tunnel send each write at once:
//! `TCP_NODELAY` is read from the sockets of the real accept loop. Linux only:
//! they are found through the kernel's socket table.

use std::net::SocketAddr;
use std::os::fd::{BorrowedFd, RawFd};

use tokio::sync::watch;

use super::*;

/// A tunnel through [`run_listener`] that is open for as long as this lives.
/// The test's own two ends keep the option off, so a lookup that picked one
/// of them would read `false`.
struct OpenTunnel {
    client: TcpStream,
    target: TcpStream,
    _shutdown: watch::Sender<()>,
    _certs: tempfile::TempDir,
}

impl OpenTunnel {
    async fn new() -> Self {
        let target_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        let certs = tempfile::tempdir().unwrap();
        let acceptor = ca::load_or_create(certs.path(), MITM_HOST).unwrap();
        let unused = Url::parse("http://127.0.0.1:9").unwrap();
        let ctx = MitmCtx::for_tests(unused.clone(), unused);
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy.local_addr().unwrap();
        let (shutdown, shutdown_rx) = watch::channel(());
        tokio::spawn(run_listener(proxy, acceptor, ctx, shutdown_rx));

        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        client
            .write_all(format!("CONNECT {target_addr} HTTP/1.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let (target, _) = target_listener.accept().await.unwrap();
        let mut answer = [0u8; 39];
        client.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"HTTP/1.1 200 Connection Established\r\n\r\n");

        assert!(!client.nodelay().unwrap(), "the test's own end stays off");
        assert!(!target.nodelay().unwrap(), "the test's own end stays off");
        Self {
            client,
            target,
            _shutdown: shutdown,
            _certs: certs,
        }
    }
}

/// `addr` as `/proc/net/tcp` prints it.
fn table_form(addr: SocketAddr) -> String {
    let SocketAddr::V4(addr) = addr else {
        panic!("the IPv4 table holds no {addr}");
    };
    let ip = u32::from_ne_bytes(addr.ip().octets());
    format!("{ip:08X}:{:04X}", addr.port())
}

/// This process's one descriptor for the socket at `local` connected to `peer`.
fn descriptor_of(local: SocketAddr, peer: SocketAddr) -> RawFd {
    let (local, peer) = (table_form(local), table_form(peer));
    let table = std::fs::read_to_string("/proc/self/net/tcp").unwrap();
    let inodes: Vec<&str> = table
        .lines()
        .map(|row| row.split_whitespace().collect::<Vec<_>>())
        .filter(|row| row.len() > 9 && row[1] == local && row[2] == peer)
        .map(|row| row[9])
        .collect();
    let [inode] = inodes[..] else {
        panic!("want one socket {local} -> {peer}, found {inodes:?}");
    };

    let link = format!("socket:[{inode}]");
    let descriptors: Vec<RawFd> = std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let target = std::fs::read_link(entry.path()).ok()?;
            (target.to_str()? == link).then(|| entry.file_name().to_str()?.parse().ok())?
        })
        .collect();
    let [descriptor] = descriptors[..] else {
        panic!("want one descriptor for {link}, found {descriptors:?}");
    };
    descriptor
}

/// `TCP_NODELAY` of the proxy's socket at the other end of `own_end`, which is
/// one of the two ends of `tunnel` the test holds.
fn proxy_end_has_nodelay(tunnel: &OpenTunnel, own_end: fn(&OpenTunnel) -> &TcpStream) -> bool {
    let own_end = own_end(tunnel);
    let descriptor = descriptor_of(own_end.peer_addr().unwrap(), own_end.local_addr().unwrap());
    // SAFETY: the descriptor stays open for the whole borrow. The proxy closes
    // a tunnel's sockets only after an end of file or an error on one of them,
    // and `tunnel` holds both outer ends open and untouched during this call.
    let borrowed = unsafe { BorrowedFd::borrow_raw(descriptor) };
    let socket = std::net::TcpStream::from(borrowed.try_clone_to_owned().unwrap());
    assert_eq!(
        (socket.local_addr().unwrap(), socket.peer_addr().unwrap()),
        (own_end.peer_addr().unwrap(), own_end.local_addr().unwrap()),
        "the socket read is the proxy's end"
    );
    socket.nodelay().unwrap()
}

#[tokio::test]
async fn an_accepted_connection_has_tcp_nodelay() {
    let tunnel = OpenTunnel::new().await;

    assert!(proxy_end_has_nodelay(&tunnel, |tunnel| &tunnel.client));
}

#[tokio::test]
async fn the_outgoing_side_of_a_tunnel_has_tcp_nodelay() {
    let tunnel = OpenTunnel::new().await;

    assert!(proxy_end_has_nodelay(&tunnel, |tunnel| &tunnel.target));
}
