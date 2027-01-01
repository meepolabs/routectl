//! Linux only: no other system keeps the port after the call.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::fd::AsRawFd;

use nix::libc;
use tokio::net::TcpSocket;

use super::reserve_port;
use crate::child_process::in_child;

/// The socket option of `linux/in.h`, which the `libc` crate does not define.
const IP_LOCAL_PORT_RANGE: libc::c_int = 51;

const PORT_ENV: &str = "ROUTECTL_TESTKIT_RESERVED_PORT";

/// A socket without `SO_REUSEADDR` can bind the number only once nothing
/// holds it.
#[test]
fn a_reserved_port_stays_taken_after_the_call_returns() {
    let port = reserve_port();

    let exclusive = TcpSocket::new_v4().unwrap();
    let bound = exclusive.bind((Ipv4Addr::LOCALHOST, port).into());

    assert_eq!(
        bound.map_err(|why| why.kind()),
        Err(ErrorKind::AddrInUse),
        "port {port} must still be held"
    );
}

/// Let the OS choose `socket`'s port from `port` alone. False on a kernel
/// older than 6.3, which has no such option.
fn choose_only(socket: &TcpSocket, port: u16) -> bool {
    let range = u32::from(port) << 16 | u32::from(port);
    // SAFETY: the descriptor is open for the whole call, and the pointer and
    // length describe one live `u32`.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            IP_LOCAL_PORT_RANGE,
            (&raw const range).cast(),
            size_of::<u32>() as libc::socklen_t,
        )
    };
    if set == 0 {
        return true;
    }
    let why = std::io::Error::last_os_error();
    assert_eq!(why.raw_os_error(), Some(libc::ENOPROTOOPT), "{why}");
    false
}

/// A socket whose only possible port is the reserved one gets none, both
/// when it binds port 0 and when it connects. A kernel that cannot narrow
/// the choice proves nothing here;
/// [`a_reserved_port_stays_taken_after_the_call_returns`] needs no option.
#[tokio::test]
async fn the_os_never_chooses_a_reserved_port() {
    let port = reserve_port();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();

    for reuse in [false, true] {
        let binder = TcpSocket::new_v4().unwrap();
        binder.set_reuseaddr(reuse).unwrap();
        if !choose_only(&binder, port) {
            eprintln!("this kernel has no IP_LOCAL_PORT_RANGE; nothing was checked");
            return;
        }
        assert_eq!(
            binder
                .bind((Ipv4Addr::LOCALHOST, 0).into())
                .map_err(|why| why.kind()),
            Err(ErrorKind::AddrInUse),
            "binding port 0, SO_REUSEADDR {reuse}"
        );
    }
    let client = TcpSocket::new_v4().unwrap();
    assert!(choose_only(&client, port));
    let connected = client.connect(listener.local_addr().unwrap()).await;
    assert_eq!(
        connected.map(|_| ()).map_err(|why| why.kind()),
        Err(ErrorKind::AddrNotAvailable),
        "a connection's own port"
    );
}

#[test]
fn a_reserved_port_refuses_connections_until_a_listener_binds_it() {
    let port = reserve_port();

    let before = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port));
    let after = TcpStream::connect((Ipv4Addr::LOCALHOST, port));

    assert_eq!(
        before.map(|_| ()).map_err(|why| why.kind()),
        Err(ErrorKind::ConnectionRefused)
    );
    listener.expect("a listener binds the reserved port by number");
    after.expect("the listener is reachable on the reserved port");
}

#[test]
fn a_child_process_binds_the_port_its_parent_reserved() {
    in_child(
        module_path!(),
        "a_child_process_binds_the_port_its_parent_reserved",
        &[(PORT_ENV, reserve_port().to_string())],
        |_| {
            let port: u16 = std::env::var(PORT_ENV).unwrap().parse().unwrap();

            let _listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                .expect("a child binds the port its parent reserved");

            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("the child's listener answers");
        },
    );
}

#[test]
fn a_child_process_does_not_inherit_the_reserving_socket() {
    const SOCKET_ENV: &str = "ROUTECTL_TESTKIT_RESERVED_SOCKET";

    fn open_descriptors() -> Vec<String> {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .map(|target| target.display().to_string())
            .collect()
    }

    let socket = super::bound_socket();
    let link = std::fs::read_link(format!("/proc/self/fd/{}", socket.as_raw_fd())).unwrap();
    let name = link.display().to_string();
    assert!(name.starts_with("socket:["), "{name}");
    assert!(
        open_descriptors().contains(&name),
        "control: the listing shows a socket its process holds"
    );

    in_child(
        module_path!(),
        "a_child_process_does_not_inherit_the_reserving_socket",
        &[(SOCKET_ENV, name)],
        |_| {
            let parents = std::env::var(SOCKET_ENV).unwrap();
            let open = open_descriptors();
            assert!(!open.contains(&parents), "{parents} is open in {open:?}");
        },
    );
}
