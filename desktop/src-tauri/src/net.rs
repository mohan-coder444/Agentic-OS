// The both-or-neither loopback bind shared by the UI server (Stage 1) and
// the gateway (Stage 2). Every socket is bound before any is served, so a
// failure on the second address drops the first one before it ever accepts
// a connection.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use socket2::{Domain, Protocol, Socket, Type};

use crate::server::Error;

// Both loopback addresses are bound because WebView2 may resolve `localhost`
// to either. Binding only one of them makes the app fail on the other.
pub(crate) const LOOPBACK: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
];

/// Binds both loopback addresses on `port` (0 picks one) or neither.
pub(crate) fn bind_both(port: u16) -> Result<Vec<std::net::TcpListener>, Error> {
    // An ephemeral IPv4 port can happen to be taken on IPv6. Only then is it
    // worth trying another one; a fixed port fails at once.
    let attempts = if port == 0 { 8 } else { 1 };
    let mut last = None;
    for _ in 0..attempts {
        let first = bind_one(LOOPBACK[0], port)?;
        let bound = first
            .local_addr()
            .map(|a| a.port())
            .map_err(|source| Error::new(LOOPBACK[0], port, source))?;
        match bind_one(LOOPBACK[1], bound) {
            Ok(second) => return Ok(vec![first, second]),
            Err(error) => {
                drop(first);
                let retry = port == 0 && error.kind() == io::ErrorKind::AddrInUse;
                last = Some(error);
                if !retry {
                    break;
                }
            }
        }
    }
    Err(last.expect("at least one attempt"))
}

fn bind_one(host: IpAddr, port: u16) -> Result<std::net::TcpListener, Error> {
    let fail = |source| Error::new(host, port, source);
    let addr = SocketAddr::new(host, port);
    let socket =
        Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP)).map_err(fail)?;
    if host.is_ipv6() {
        socket.set_only_v6(true).map_err(fail)?;
    }
    exclusive(&socket).map_err(fail)?;
    socket.bind(&addr.into()).map_err(fail)?;
    socket.listen(1024).map_err(fail)?;
    socket.set_nonblocking(true).map_err(fail)?;
    Ok(socket.into())
}

// Without SO_EXCLUSIVEADDRUSE, Windows lets another process bind the same
// address with SO_REUSEADDR and take over connections meant for the app.
#[cfg(windows)]
fn exclusive(socket: &Socket) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};
    let on: i32 = 1;
    // SAFETY: the socket is open for the duration of the call, and optval
    // points to a live i32 whose size is passed as optlen.
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&on as *const i32).cast(),
            size_of::<i32>() as i32,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn exclusive(_socket: &Socket) -> io::Result<()> {
    Ok(())
}
