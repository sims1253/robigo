//! Socket connections: `socketConnection`, `serverSocket`, `socketAccept`,
//! `sockSelect`, `socketTimeout` (GNU R's `connections.c`, and `sockconn.c`,
//! `Rsock.c`, `sock.c` of its internet module).

use super::{Conn, Imp, NA_INTEGER, OpenResult, checked_open, conn_number_check, next_connection, publish, with_conn};
use robigo_rtbuiltins::coerce::vector::{as_integer_warn, as_real_warn};
use robigo_rtbuiltins::util::as_logical;
use robigo_rtcore::{Args, Char, Cx, Lgl, Out, RResult, Root};

use pal::{
    EBADF, EINTR, EWOULDBLOCK, OwnedSock, PollFd, TOO_LARGE, fd_too_large, pollfd, pollfd_ready, pollfd_too_large,
    socket_accept, socket_connect, socket_listen, socket_nodelay, socket_poll_intr, socket_recv, socket_send,
    socket_wait,
};

/// `struct sockconn` (`sockconn.c`).
/// Outcome of a socket read (`SockConn::read_bytes`).
pub(crate) enum SockRead {
    Done(usize, bool),
    /// Interrupted after copying `usize` bytes into the caller's buffer.
    Interrupted(usize),
}

/// Outcome of a socket write (`SockConn::write_bytes`).
pub(crate) enum SockWrite {
    Done(bool),
    /// Interrupted after sending `usize` bytes from the caller's buffer.
    Interrupted(usize),
}

pub(crate) struct SockConn {
    port: i32,
    server: bool,
    serverfd: Option<OwnedSock>,
    timeout: i32,
    nodelay: bool,
    fd: Option<OwnedSock>,
    inbuf: Vec<u8>,
    pstart: usize,
    pend: usize,
}

/// `struct servsockconn` (`sockconn.c`).
pub(crate) struct ServSockConn {
    pub(crate) port: i32,
    pub(crate) fd: Option<OwnedSock>,
}

impl SockConn {
    fn new(port: i32, server: bool, serverfd: Option<OwnedSock>, timeout: i32, nodelay: bool) -> SockConn {
        SockConn { port, server, serverfd, timeout, nodelay, fd: None, inbuf: vec![0; 4096], pstart: 0, pend: 0 }
    }

    // R: Rsock.c:R_SockRead
    fn recv(&mut self, blocking: bool, allow_intr: bool) -> isize {
        let Some(fd) = &self.fd else { return -(EBADF as isize) };
        loop {
            if blocking {
                let w = socket_wait(fd, false, self.timeout, allow_intr);
                if w != 0 {
                    return if w < 0 { w } else { 0 };
                }
            }
            match socket_recv(fd, &mut self.inbuf) {
                Ok(n) => return n as isize,
                Err(e) if e == EWOULDBLOCK && blocking => continue,
                Err(e) => return -(e as isize),
            }
        }
    }

    /// `sock_read_helper`: returns `(bytes_read, incomplete)`, or `Interrupted`
    /// carrying the number of bytes already copied into `out`.
    // R: sockconn.c:sock_read_helper
    pub(crate) fn read_bytes(&mut self, out: &mut [u8], blocking: bool, allow_intr: bool) -> SockRead {
        let mut nread = 0;
        while nread < out.len() {
            if self.pstart == self.pend {
                self.pstart = 0;
                self.pend = 0;
                let res = loop {
                    let res = self.recv(blocking, allow_intr);
                    if res != -(EINTR as isize) || (allow_intr && robigo_rtcore::sigint_pending()) {
                        break res;
                    }
                };
                if res == -(EINTR as isize) && allow_intr && robigo_rtcore::sigint_pending() {
                    return SockRead::Interrupted(nread);
                }
                if !blocking && res == -(EWOULDBLOCK as isize) {
                    return SockRead::Done(nread, true);
                }
                if res <= 0 {
                    return SockRead::Done(nread, false);
                }
                self.pend = res as usize;
            }
            let n = (out.len() - nread).min(self.pend - self.pstart);
            out[nread..nread + n].copy_from_slice(&self.inbuf[self.pstart..self.pstart + n]);
            self.pstart += n;
            nread += n;
        }
        SockRead::Done(nread, false)
    }

    /// `R_SockWrite`: returns whether all bytes were written, or `Interrupted`
    /// carrying how many bytes were already sent.
    // R: Rsock.c:R_SockWrite
    pub(crate) fn write_bytes(&mut self, bytes: &[u8], allow_intr: bool) -> SockWrite {
        let Some(fd) = &self.fd else { return SockWrite::Done(false) };
        let mut sent = 0;
        while sent < bytes.len() {
            let w = socket_wait(fd, true, self.timeout, allow_intr);
            if w != 0 {
                if w == -(EINTR as isize) && allow_intr && robigo_rtcore::sigint_pending() {
                    return SockWrite::Interrupted(sent);
                }
                return SockWrite::Done(false);
            }
            match socket_send(fd, &bytes[sent..]) {
                Ok(n) => sent += n,
                Err(e) if e == EWOULDBLOCK => continue,
                Err(e) if e == EINTR && allow_intr && robigo_rtcore::sigint_pending() => {
                    return SockWrite::Interrupted(sent);
                }
                Err(e) if e == EINTR => continue,
                Err(_) => return SockWrite::Done(false),
            }
        }
        SockWrite::Done(true)
    }

    pub(crate) fn close(&mut self) {
        self.fd = None;
    }

    pub(crate) fn release_server(&mut self) {
        self.serverfd = None;
    }
}

/// `sock_open(con)` (`sockconn.c:sock_open`).
// R: sockconn.c:sock_open
pub(crate) fn sock_open(c: &mut Conn, allow_intr: bool) -> OpenResult {
    if cfg!(not(any(unix, windows))) {
        return Err("socket connections are not available on this system".to_string());
    }
    let host = String::from_utf8_lossy(&c.description).into_owned();
    let (canwrite, blocking, mode) = (c.canwrite(), c.blocking(), c.mode());
    let Imp::Sock(this) = &mut c.imp else { unreachable!() };
    let timeout = if this.timeout == NA_INTEGER || this.timeout <= 0 { 60 } else { this.timeout };
    this.pstart = 0;
    this.pend = 0;
    let (port, server, nodelay) = (this.port, this.server, this.nodelay);
    let serverfd = this.serverfd.take();
    let (fd, description) = if server {
        let (fd, name) = match serverfd {
            None => {
                let Some(sock1) = socket_listen(port) else {
                    return Err(format!("port {port} cannot be opened"));
                };
                if fd_too_large(&sock1) {
                    return Err(TOO_LARGE.to_string());
                }
                let Some(accepted) = socket_accept(&sock1, timeout, allow_intr) else {
                    return Err("problem in listening on this socket".to_string());
                };
                accepted
            }
            Some(listening) => {
                let accepted = socket_accept(&listening, timeout, allow_intr);
                this.serverfd = Some(listening);
                match accepted {
                    Some(accepted) => accepted,
                    None => return Err("problem in accepting connections on this socket".to_string()),
                }
            }
        };
        if fd_too_large(&fd) && (canwrite || blocking) {
            return Err(TOO_LARGE.to_string());
        }
        (fd, format!("<-{name}:{port}"))
    } else {
        match socket_connect(port, &host, timeout, allow_intr) {
            Some(fd) => (fd, format!("->{host}:{port}")),
            None => return Err(format!("{host}:{port} cannot be opened")),
        }
    };
    if nodelay {
        socket_nodelay(&fd);
    }
    this.fd = Some(fd);
    c.set_description(description.as_bytes());
    c.set_isopen(true);
    c.set_text(!(mode.len() >= 2 && mode.ends_with('b')));
    c.c.save = crate::rconn::NO_SAVE;
    Ok(())
}

/// Reverse-resolve a peer socket address to its hostname, or `"unknown"`.
// R: modules/internet/sock.c:Sock_listen (gethostbyaddr)
pub fn peer_hostname(addr: std::net::SocketAddr) -> String {
    pal::peer_hostname(addr)
}

#[cfg(unix)]
mod pal {
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

    pub(super) const FD_LIMIT: i32 = libc::FD_SETSIZE as i32;
    pub(super) const TOO_LARGE: &str = "file descriptor is too large for select()";
    pub(super) const EBADF: i32 = libc::EBADF;
    pub(super) const EINTR: i32 = libc::EINTR;
    pub(super) const EWOULDBLOCK: i32 = libc::EWOULDBLOCK;

    pub(super) type PollFd = libc::pollfd;

    pub(crate) struct OwnedSock(OwnedFd);

    impl OwnedSock {
        pub(super) fn try_clone(&self) -> Option<Self> {
            self.0.try_clone().ok().map(OwnedSock)
        }
    }

    pub(super) fn fd_too_large(fd: &OwnedSock) -> bool {
        fd.0.as_raw_fd() >= FD_LIMIT
    }

    pub(super) fn pollfd_too_large(pfd: &PollFd) -> bool {
        pfd.fd >= FD_LIMIT
    }

    pub(super) fn pollfd_ready(pfd: &PollFd) -> bool {
        pfd.revents != 0
    }

    fn socket_errno() -> i32 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    const SOCKET_WAIT: robigo_inputs::Why =
        robigo_inputs::Why::process("a socket wait's timeout", "a duration within this process");

    pub(super) fn socket_poll_intr(
        fds: &mut [PollFd],
        timeout: f64,
        check_intr: &mut dyn FnMut() -> bool,
    ) -> Result<bool, i32> {
        let timeout = if timeout.is_nan() { -1.0 } else { timeout };
        let start = robigo_inputs::instant(SOCKET_WAIT);
        loop {
            if check_intr() {
                return Err(EINTR);
            }
            let left = timeout - start.elapsed().as_secs_f64();
            let ms = if timeout < 0.0 { 100.0 } else { (left.max(0.0) * 1e3).ceil().min(100.0) };
            // SAFETY: `fds` is a live mutable slice passed with its exact length.
            #[allow(unsafe_code)]
            let howmany = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms as libc::c_int) };
            if howmany < 0 {
                let e = socket_errno();
                if e == EINTR {
                    if check_intr() {
                        return Err(EINTR);
                    }
                    continue;
                }
                return Err(e);
            }
            if howmany > 0 {
                return Ok(true);
            }
            if timeout >= 0.0 && start.elapsed().as_secs_f64() >= timeout {
                return Ok(false);
            }
        }
    }

    fn socket_poll(fds: &mut [PollFd], timeout: f64, allow_intr: bool) -> Result<bool, i32> {
        socket_poll_intr(fds, timeout, &mut || allow_intr && robigo_rtcore::sigint_pending())
    }

    pub(super) fn pollfd(fd: Option<&OwnedSock>, write: bool) -> PollFd {
        let fd = fd.map_or(-1, |f| f.0.as_raw_fd());
        libc::pollfd { fd, events: if write { libc::POLLOUT } else { libc::POLLIN }, revents: 0 }
    }

    pub(super) fn socket_wait(fd: &OwnedSock, write: bool, timeout: i32, allow_intr: bool) -> isize {
        if fd.0.as_raw_fd() >= FD_LIMIT {
            return -(libc::EINVAL as isize);
        }
        match socket_poll(&mut [pollfd(Some(fd), write)], timeout as f64, allow_intr) {
            Ok(true) => 0,
            Ok(false) => 1,
            Err(e) => -(e as isize),
        }
    }

    fn set_nonblocking(fd: BorrowedFd<'_>) -> bool {
        let fd = fd.as_raw_fd();
        // SAFETY: fcntl with integer arguments on a live descriptor.
        #[allow(unsafe_code)]
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL, 0);
            flags != -1 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) != -1
        }
    }

    fn set_int_option(fd: BorrowedFd<'_>, level: i32, name: i32) {
        let val: libc::c_int = 1;
        let (p, size) = (&val as *const _ as *const libc::c_void, size_of::<libc::c_int>() as _);
        // SAFETY: `val` is a live `c_int` of the stated size.
        #[allow(unsafe_code)]
        unsafe {
            libc::setsockopt(fd.as_raw_fd(), level, name, p, size)
        };
    }

    fn new_socket(domain: i32, protocol: i32) -> Option<OwnedFd> {
        // SAFETY: `socket(2)` returns a fresh file descriptor owned exclusively by us.
        #[allow(unsafe_code)]
        let sock = unsafe {
            let s = libc::socket(domain, libc::SOCK_STREAM, protocol);
            (s >= 0).then(|| OwnedFd::from_raw_fd(s))
        }?;
        #[cfg(target_vendor = "apple")]
        set_int_option(sock.as_fd(), libc::SOL_SOCKET, libc::SO_NOSIGPIPE);
        Some(sock)
    }

    fn inet_addr(ip: std::net::Ipv4Addr, port: i32) -> libc::sockaddr_in {
        // SAFETY: `sockaddr_in` is plain data, valid when zeroed.
        #[allow(unsafe_code)]
        let mut a: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        a.sin_family = libc::AF_INET as _;
        a.sin_port = (port as u16).to_be();
        a.sin_addr.s_addr = u32::from(ip).to_be();
        a
    }

    fn set_cloexec(fd: BorrowedFd<'_>) -> bool {
        // SAFETY: `fd` is a live open descriptor.
        #[allow(unsafe_code)]
        unsafe {
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFD, 0);
            flags != -1 && libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) != -1
        }
    }

    pub(super) fn socket_listen(port: i32) -> Option<OwnedSock> {
        let sock = new_socket(libc::AF_INET, 0)?;
        if !set_nonblocking(sock.as_fd()) || !set_cloexec(sock.as_fd()) {
            return None;
        }
        set_int_option(sock.as_fd(), libc::SOL_SOCKET, libc::SO_REUSEADDR);
        let fd = sock.as_raw_fd();
        let server = inet_addr(std::net::Ipv4Addr::UNSPECIFIED, port);
        let size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        // SAFETY: `fd` is a live socket and `server` is a valid `sockaddr_in`.
        #[allow(unsafe_code)]
        unsafe {
            if libc::bind(fd, &server as *const _ as *const libc::sockaddr, size) < 0
                || libc::listen(fd, libc::SOMAXCONN) < 0
            {
                return None;
            }
        }
        Some(OwnedSock(sock))
    }

    pub(super) fn peer_hostname(addr: std::net::SocketAddr) -> String {
        match addr {
            std::net::SocketAddr::V4(v4) => peer_name(&inet_addr(*v4.ip(), i32::from(v4.port()))),
            std::net::SocketAddr::V6(_) => "unknown".to_string(),
        }
    }

    fn peer_name(addr: &libc::sockaddr_in) -> String {
        let mut host = [0 as libc::c_char; 256];
        // SAFETY: `addr` and `host` are live with their stated sizes.
        #[allow(unsafe_code)]
        let rc = unsafe {
            libc::getnameinfo(
                addr as *const _ as *const libc::sockaddr,
                size_of::<libc::sockaddr_in>() as libc::socklen_t,
                host.as_mut_ptr(),
                host.len() as _,
                std::ptr::null_mut(),
                0,
                libc::NI_NAMEREQD,
            )
        };
        if rc != 0 {
            return "unknown".to_string();
        }
        // SAFETY: `getnameinfo` succeeded and wrote a NUL-terminated string into `host`.
        #[allow(unsafe_code)]
        unsafe { std::ffi::CStr::from_ptr(host.as_ptr()) }.to_string_lossy().into_owned()
    }

    pub(super) fn socket_accept(fd: &OwnedSock, timeout: i32, allow_intr: bool) -> Option<(OwnedSock, String)> {
        if fd.0.as_raw_fd() >= FD_LIMIT {
            return None;
        }
        let start = robigo_inputs::instant(SOCKET_WAIT);
        loop {
            let left = (timeout as f64 - start.elapsed().as_secs_f64()).max(0.0);
            match socket_poll(&mut [pollfd(Some(fd), false)], left, allow_intr) {
                Err(EINTR) if allow_intr && robigo_rtcore::sigint_pending() => return None,
                Err(EINTR) => continue,
                Err(_) | Ok(false) => return None,
                Ok(true) => {}
            }
            // SAFETY: `sockaddr_in` is plain data and `accept` populates it.
            #[allow(unsafe_code)]
            let mut client: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            let mut len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
            // SAFETY: `fd` is live and `client`/`len` are valid out-parameters.
            #[allow(unsafe_code)]
            let s = unsafe { libc::accept(fd.0.as_raw_fd(), &mut client as *mut _ as *mut libc::sockaddr, &mut len) };
            if s < 0 {
                match socket_errno() {
                    libc::EINTR | libc::EINPROGRESS | libc::EWOULDBLOCK | libc::ECONNABORTED | libc::EPROTO => continue,
                    _ => return None,
                }
            }
            // SAFETY: `accept` returned a fresh descriptor owned exclusively by us.
            #[allow(unsafe_code)]
            let s = unsafe { OwnedFd::from_raw_fd(s) };
            if !set_nonblocking(s.as_fd()) || !set_cloexec(s.as_fd()) {
                return None;
            }
            #[cfg(target_vendor = "apple")]
            set_int_option(s.as_fd(), libc::SOL_SOCKET, libc::SO_NOSIGPIPE);
            return Some((OwnedSock(s), peer_name(&client)));
        }
    }

    pub(super) fn socket_connect(port: i32, host: &str, timeout: i32, allow_intr: bool) -> Option<OwnedSock> {
        let ip = std::net::ToSocketAddrs::to_socket_addrs(&(host, port as u16))
            .ok()
            .and_then(|mut a| {
                a.find_map(|a| match a {
                    std::net::SocketAddr::V4(v) => Some(*v.ip()),
                    _ => None,
                })
            })
            .or_else(|| (host == "localhost").then_some(std::net::Ipv4Addr::LOCALHOST))?;
        let s = new_socket(libc::PF_INET, libc::IPPROTO_TCP)?;
        if !set_nonblocking(s.as_fd()) || !set_cloexec(s.as_fd()) {
            return None;
        }
        let server = inet_addr(ip, port);
        let size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        // SAFETY: `s` is live and `server` is a valid `sockaddr_in`.
        #[allow(unsafe_code)]
        if unsafe { libc::connect(s.as_raw_fd(), &server as *const _ as *const libc::sockaddr, size) } == 0 {
            return Some(OwnedSock(s));
        }
        let sock = OwnedSock(s);
        if !matches!(socket_errno(), libc::EINPROGRESS | libc::EWOULDBLOCK)
            || socket_wait(&sock, true, timeout, allow_intr) != 0
        {
            return None;
        }
        let mut status: libc::c_int = 0;
        let mut len = size_of::<libc::c_int>() as libc::socklen_t;
        let p = &mut status as *mut _ as *mut libc::c_void;
        // SAFETY: `p` and `len` describe the live `c_int`.
        #[allow(unsafe_code)]
        let rc = unsafe { libc::getsockopt(sock.0.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, p, &mut len) };
        (rc == 0 && status == 0).then_some(sock)
    }

    pub(super) fn socket_recv(fd: &OwnedSock, buf: &mut [u8]) -> Result<usize, i32> {
        // SAFETY: `buf` is a live mutable slice.
        #[allow(unsafe_code)]
        let res = unsafe { libc::recv(fd.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        if res < 0 { Err(socket_errno()) } else { Ok(res as usize) }
    }

    pub(super) fn socket_send(fd: &OwnedSock, buf: &[u8]) -> Result<usize, i32> {
        #[cfg(target_vendor = "apple")]
        let flags = 0;
        #[cfg(not(target_vendor = "apple"))]
        let flags = libc::MSG_NOSIGNAL;
        // SAFETY: `buf` is a live slice.
        #[allow(unsafe_code)]
        let res = unsafe { libc::send(fd.0.as_raw_fd(), buf.as_ptr().cast(), buf.len(), flags) };
        if res < 0 { Err(socket_errno()) } else { Ok(res as usize) }
    }

    pub(super) fn socket_nodelay(fd: &OwnedSock) {
        set_int_option(fd.0.as_fd(), libc::IPPROTO_TCP, libc::TCP_NODELAY);
    }
}

#[cfg(windows)]
mod pal {
    use std::ffi::{c_char, c_int};
    use std::sync::{Arc, OnceLock};

    pub(super) const TOO_LARGE: &str = "file descriptor is too large for select()";
    pub(super) const EBADF: i32 = 10009; // WSAEBADF
    pub(super) const EINTR: i32 = 10004; // WSAEINTR
    pub(super) const EWOULDBLOCK: i32 = 10035; // WSAEWOULDBLOCK
    const WSAEINPROGRESS: i32 = 10036;
    const WSAECONNABORTED: i32 = 10053;
    const INVALID_SOCKET: usize = !0usize;
    const AF_INET: c_int = 2;
    const SOCK_STREAM: c_int = 1;
    const IPPROTO_TCP: c_int = 6;
    const SOL_SOCKET: c_int = 0xffff;
    const SO_REUSEADDR: c_int = 4;
    const SO_ERROR: c_int = 0x1007;
    const TCP_NODELAY: c_int = 1;
    const SOMAXCONN: c_int = 0x7fff_ffff;
    const NI_NAMEREQD: c_int = 0x04;
    const FIONBIO: i32 = 0x8004_667eu32 as i32;
    const POLLIN: i16 = 0x0300; // POLLRDNORM | POLLRDBAND
    const POLLOUT: i16 = 0x0010; // POLLWRNORM

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct PollFd {
        fd: usize,
        events: i16,
        revents: i16,
    }

    #[repr(C)]
    struct SockAddrIn {
        sin_family: u16,
        sin_port: u16,
        sin_addr: u32,
        sin_zero: [u8; 8],
    }

    /// Opaque `WSADATA` stand-in (408 bytes on x86_64 with an 8-aligned
    /// `lpVendorInfo` pointer member, so 8-byte alignment is required).
    #[repr(C, align(8))]
    struct WsaData {
        data: [u8; 512],
    }

    #[allow(unsafe_code)]
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAStartup(version: u16, data: *mut WsaData) -> c_int;
        fn WSAGetLastError() -> c_int;
        fn WSAPoll(fds: *mut PollFd, nfds: u32, timeout: c_int) -> c_int;
        fn socket(af: c_int, sock_type: c_int, protocol: c_int) -> usize;
        fn closesocket(s: usize) -> c_int;
        fn ioctlsocket(s: usize, cmd: i32, argp: *mut u32) -> c_int;
        fn setsockopt(s: usize, level: c_int, optname: c_int, optval: *const c_char, optlen: c_int) -> c_int;
        fn getsockopt(s: usize, level: c_int, optname: c_int, optval: *mut c_char, optlen: *mut c_int) -> c_int;
        fn bind(s: usize, name: *const SockAddrIn, namelen: c_int) -> c_int;
        fn listen(s: usize, backlog: c_int) -> c_int;
        fn accept(s: usize, addr: *mut SockAddrIn, addrlen: *mut c_int) -> usize;
        fn connect(s: usize, name: *const SockAddrIn, namelen: c_int) -> c_int;
        fn recv(s: usize, buf: *mut c_char, len: c_int, flags: c_int) -> c_int;
        fn send(s: usize, buf: *const c_char, len: c_int, flags: c_int) -> c_int;
        fn getnameinfo(
            sa: *const SockAddrIn,
            salen: c_int,
            host: *mut c_char,
            hostlen: u32,
            serv: *mut c_char,
            servlen: u32,
            flags: c_int,
        ) -> c_int;
    }

    fn ensure_wsa() -> Result<(), i32> {
        static INIT: OnceLock<Result<(), i32>> = OnceLock::new();
        *INIT.get_or_init(|| {
            let mut data = WsaData { data: [0; 512] };
            // SAFETY: `WSAStartup` initializes Winsock 2.2 into `data`.
            #[allow(unsafe_code)]
            let rc = unsafe { WSAStartup(0x0202, &mut data) };
            if rc != 0 { Err(rc) } else { Ok(()) }
        })
    }

    struct RawSock(usize);

    impl Drop for RawSock {
        fn drop(&mut self) {
            if self.0 != INVALID_SOCKET {
                // SAFETY: `self.0` is an exclusively owned Winsock handle.
                #[allow(unsafe_code)]
                unsafe {
                    let _ = closesocket(self.0);
                }
            }
        }
    }

    pub(crate) struct OwnedSock(Arc<RawSock>);

    impl OwnedSock {
        fn from_raw(s: usize) -> Self {
            OwnedSock(Arc::new(RawSock(s)))
        }

        fn raw(&self) -> usize {
            self.0.0
        }

        pub(super) fn try_clone(&self) -> Option<Self> {
            Some(OwnedSock(Arc::clone(&self.0)))
        }
    }

    pub(super) fn fd_too_large(_fd: &OwnedSock) -> bool {
        false
    }

    pub(super) fn pollfd_too_large(_pfd: &PollFd) -> bool {
        false
    }

    pub(super) fn pollfd_ready(pfd: &PollFd) -> bool {
        pfd.revents != 0
    }

    fn socket_errno() -> i32 {
        // SAFETY: `WSAGetLastError` reads thread-local Winsock error code.
        #[allow(unsafe_code)]
        unsafe {
            WSAGetLastError()
        }
    }

    const SOCKET_WAIT: robigo_inputs::Why =
        robigo_inputs::Why::process("a socket wait's timeout", "a duration within this process");

    pub(super) fn socket_poll_intr(
        fds: &mut [PollFd],
        timeout: f64,
        check_intr: &mut dyn FnMut() -> bool,
    ) -> Result<bool, i32> {
        ensure_wsa()?;
        let timeout = if timeout.is_nan() { -1.0 } else { timeout };
        let start = robigo_inputs::instant(SOCKET_WAIT);
        loop {
            if check_intr() {
                return Err(EINTR);
            }
            let left = timeout - start.elapsed().as_secs_f64();
            let ms = if timeout < 0.0 { 100.0 } else { (left.max(0.0) * 1e3).ceil().min(100.0) };
            let howmany = if fds.is_empty() || fds.iter().all(|f| f.fd == INVALID_SOCKET) {
                std::thread::sleep(std::time::Duration::from_millis(ms as u64));
                0
            } else {
                // SAFETY: `fds` is a live mutable slice passed with its exact length.
                #[allow(unsafe_code)]
                unsafe {
                    WSAPoll(fds.as_mut_ptr(), fds.len() as u32, ms as c_int)
                }
            };
            if howmany < 0 {
                let e = socket_errno();
                if e == EINTR {
                    if check_intr() {
                        return Err(EINTR);
                    }
                    continue;
                }
                return Err(e);
            }
            if howmany > 0 {
                return Ok(true);
            }
            if timeout >= 0.0 && start.elapsed().as_secs_f64() >= timeout {
                return Ok(false);
            }
        }
    }

    fn socket_poll(fds: &mut [PollFd], timeout: f64, allow_intr: bool) -> Result<bool, i32> {
        socket_poll_intr(fds, timeout, &mut || allow_intr && robigo_rtcore::sigint_pending())
    }

    pub(super) fn pollfd(fd: Option<&OwnedSock>, write: bool) -> PollFd {
        let fd = fd.map_or(INVALID_SOCKET, OwnedSock::raw);
        PollFd { fd, events: if write { POLLOUT } else { POLLIN }, revents: 0 }
    }

    pub(super) fn socket_wait(fd: &OwnedSock, write: bool, timeout: i32, allow_intr: bool) -> isize {
        match socket_poll(&mut [pollfd(Some(fd), write)], timeout as f64, allow_intr) {
            Ok(true) => 0,
            Ok(false) => 1,
            Err(e) => -(e as isize),
        }
    }

    fn set_nonblocking(s: usize) -> bool {
        let mut mode: u32 = 1;
        // SAFETY: `s` is a valid socket and `mode` is a live `u32`.
        #[allow(unsafe_code)]
        unsafe {
            ioctlsocket(s, FIONBIO, &mut mode) == 0
        }
    }

    fn set_int_option(s: usize, level: c_int, name: c_int) {
        let val: c_int = 1;
        // SAFETY: `val` is a live `c_int` of the stated size.
        #[allow(unsafe_code)]
        unsafe {
            let _ = setsockopt(s, level, name, (&val as *const c_int).cast(), size_of::<c_int>() as c_int);
        }
    }

    fn new_socket(domain: c_int, protocol: c_int) -> Option<OwnedSock> {
        ensure_wsa().ok()?;
        // SAFETY: `socket` creates a fresh Winsock handle.
        #[allow(unsafe_code)]
        let s = unsafe { socket(domain, SOCK_STREAM, protocol) };
        (s != INVALID_SOCKET).then(|| OwnedSock::from_raw(s))
    }

    fn inet_addr(ip: std::net::Ipv4Addr, port: i32) -> SockAddrIn {
        SockAddrIn {
            sin_family: AF_INET as u16,
            sin_port: (port as u16).to_be(),
            sin_addr: u32::from(ip).to_be(),
            sin_zero: [0; 8],
        }
    }

    pub(super) fn socket_listen(port: i32) -> Option<OwnedSock> {
        let sock = new_socket(AF_INET, 0)?;
        if !set_nonblocking(sock.raw()) {
            return None;
        }
        set_int_option(sock.raw(), SOL_SOCKET, SO_REUSEADDR);
        let server = inet_addr(std::net::Ipv4Addr::UNSPECIFIED, port);
        // SAFETY: `sock` is live and `server` is a valid `SockAddrIn`.
        #[allow(unsafe_code)]
        unsafe {
            if bind(sock.raw(), &server, size_of::<SockAddrIn>() as c_int) != 0 || listen(sock.raw(), SOMAXCONN) != 0 {
                return None;
            }
        }
        Some(sock)
    }

    pub(super) fn peer_hostname(addr: std::net::SocketAddr) -> String {
        if ensure_wsa().is_err() {
            return "unknown".to_string();
        }
        match addr {
            std::net::SocketAddr::V4(v4) => peer_name(&inet_addr(*v4.ip(), i32::from(v4.port()))),
            std::net::SocketAddr::V6(_) => "unknown".to_string(),
        }
    }

    fn peer_name(addr: &SockAddrIn) -> String {
        let mut host = [0 as c_char; 256];
        // SAFETY: `addr` and `host` are live with their stated sizes.
        #[allow(unsafe_code)]
        let rc = unsafe {
            getnameinfo(
                addr,
                size_of::<SockAddrIn>() as c_int,
                host.as_mut_ptr(),
                host.len() as u32,
                std::ptr::null_mut(),
                0,
                NI_NAMEREQD,
            )
        };
        if rc != 0 {
            return "unknown".to_string();
        }
        // SAFETY: `getnameinfo` succeeded and wrote a NUL-terminated string into `host`.
        #[allow(unsafe_code)]
        unsafe { std::ffi::CStr::from_ptr(host.as_ptr()) }.to_string_lossy().into_owned()
    }

    pub(super) fn socket_accept(fd: &OwnedSock, timeout: i32, allow_intr: bool) -> Option<(OwnedSock, String)> {
        let start = robigo_inputs::instant(SOCKET_WAIT);
        loop {
            let left = (timeout as f64 - start.elapsed().as_secs_f64()).max(0.0);
            match socket_poll(&mut [pollfd(Some(fd), false)], left, allow_intr) {
                Err(EINTR) if allow_intr && robigo_rtcore::sigint_pending() => return None,
                Err(EINTR) => continue,
                Err(_) | Ok(false) => return None,
                Ok(true) => {}
            }
            let mut client = inet_addr(std::net::Ipv4Addr::UNSPECIFIED, 0);
            let mut len = size_of::<SockAddrIn>() as c_int;
            // SAFETY: `fd` is live and `client`/`len` are valid out-parameters.
            #[allow(unsafe_code)]
            let s = unsafe { accept(fd.raw(), &mut client, &mut len) };
            if s == INVALID_SOCKET {
                match socket_errno() {
                    EINTR | WSAEINPROGRESS | EWOULDBLOCK | WSAECONNABORTED => continue,
                    _ => return None,
                }
            }
            let sock = OwnedSock::from_raw(s);
            if !set_nonblocking(sock.raw()) {
                return None;
            }
            return Some((sock, peer_name(&client)));
        }
    }

    pub(super) fn socket_connect(port: i32, host: &str, timeout: i32, allow_intr: bool) -> Option<OwnedSock> {
        ensure_wsa().ok()?;
        let ip = std::net::ToSocketAddrs::to_socket_addrs(&(host, port as u16))
            .ok()
            .and_then(|mut a| {
                a.find_map(|a| match a {
                    std::net::SocketAddr::V4(v) => Some(*v.ip()),
                    _ => None,
                })
            })
            .or_else(|| (host == "localhost").then_some(std::net::Ipv4Addr::LOCALHOST))?;
        let sock = new_socket(AF_INET, IPPROTO_TCP)?;
        if !set_nonblocking(sock.raw()) {
            return None;
        }
        let server = inet_addr(ip, port);
        // SAFETY: `sock` is live and `server` is a valid `SockAddrIn`.
        #[allow(unsafe_code)]
        if unsafe { connect(sock.raw(), &server, size_of::<SockAddrIn>() as c_int) } == 0 {
            return Some(sock);
        }
        if !matches!(socket_errno(), WSAEINPROGRESS | EWOULDBLOCK) || socket_wait(&sock, true, timeout, allow_intr) != 0
        {
            return None;
        }
        let mut status: c_int = 0;
        let mut len = size_of::<c_int>() as c_int;
        // SAFETY: `status` and `len` describe the live `c_int`.
        #[allow(unsafe_code)]
        let rc = unsafe { getsockopt(sock.raw(), SOL_SOCKET, SO_ERROR, (&mut status as *mut c_int).cast(), &mut len) };
        (rc == 0 && status == 0).then_some(sock)
    }

    pub(super) fn socket_recv(fd: &OwnedSock, buf: &mut [u8]) -> Result<usize, i32> {
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: `buf` is a live mutable slice.
        #[allow(unsafe_code)]
        let res = unsafe { recv(fd.raw(), buf.as_mut_ptr().cast(), len, 0) };
        if res < 0 { Err(socket_errno()) } else { Ok(res as usize) }
    }

    pub(super) fn socket_send(fd: &OwnedSock, buf: &[u8]) -> Result<usize, i32> {
        let len = buf.len().min(c_int::MAX as usize) as c_int;
        // SAFETY: `buf` is a live slice.
        #[allow(unsafe_code)]
        let res = unsafe { send(fd.raw(), buf.as_ptr().cast(), len, 0) };
        if res < 0 { Err(socket_errno()) } else { Ok(res as usize) }
    }

    pub(super) fn socket_nodelay(fd: &OwnedSock) {
        set_int_option(fd.raw(), IPPROTO_TCP, TCP_NODELAY);
    }
}

#[cfg(not(any(unix, windows)))]
mod pal {
    pub(super) const TOO_LARGE: &str = "file descriptor is too large for select()";
    pub(super) const EBADF: i32 = libc::EBADF;
    pub(super) const EINTR: i32 = libc::EINTR;
    pub(super) const EWOULDBLOCK: i32 = libc::EWOULDBLOCK;

    pub(super) struct PollFd;

    pub(crate) struct OwnedSock;

    impl OwnedSock {
        pub(super) fn try_clone(&self) -> Option<Self> {
            None
        }
    }

    pub(super) fn fd_too_large(_fd: &OwnedSock) -> bool {
        false
    }

    pub(super) fn pollfd_too_large(_pfd: &PollFd) -> bool {
        false
    }

    pub(super) fn pollfd_ready(_pfd: &PollFd) -> bool {
        false
    }

    pub(super) fn socket_poll_intr(
        _fds: &mut [PollFd],
        _timeout: f64,
        _check_intr: &mut dyn FnMut() -> bool,
    ) -> Result<bool, i32> {
        Err(libc::ENOSYS)
    }

    pub(super) fn pollfd(_fd: Option<&OwnedSock>, _write: bool) -> PollFd {
        PollFd
    }

    pub(super) fn socket_wait(_fd: &OwnedSock, _write: bool, _timeout: i32, _allow_intr: bool) -> isize {
        -(libc::ENOSYS as isize)
    }

    pub(super) fn socket_listen(_port: i32) -> Option<OwnedSock> {
        None
    }

    pub(super) fn peer_hostname(_addr: std::net::SocketAddr) -> String {
        "unknown".to_string()
    }

    pub(super) fn socket_accept(_fd: &OwnedSock, _timeout: i32, _allow_intr: bool) -> Option<(OwnedSock, String)> {
        None
    }

    pub(super) fn socket_connect(_port: i32, _host: &str, _timeout: i32, _allow_intr: bool) -> Option<OwnedSock> {
        None
    }

    pub(super) fn socket_recv(_fd: &OwnedSock, _buf: &mut [u8]) -> Result<usize, i32> {
        Err(libc::ENOSYS)
    }

    pub(super) fn socket_send(_fd: &OwnedSock, _buf: &[u8]) -> Result<usize, i32> {
        Err(libc::ENOSYS)
    }

    pub(super) fn socket_nodelay(_fd: &OwnedSock) {}
}

// ---- R builtins -------------------------------------------------------------

fn str1_arg(cx: &mut Cx, args: &Args<'_>, idx: usize, what: &str) -> RResult<String> {
    match args.get(cx, idx).as_vector::<Char<'_>>() {
        Some(sv) if sv.len() == 1 => Ok(String::from_utf8_lossy(sv.get(0).bytes()).into_owned()),
        _ => Err(cx.error(&format!("invalid '{what}' argument"))),
    }
}

fn sock_common(
    cx: &mut Cx,
    call: Root<'_>,
    host: &str,
    port: i32,
    server: bool,
    serverfd: Option<OwnedSock>,
    args: &Args<'_>,
    base_idx: usize,
    out: Out<'_>,
) -> RResult<()> {
    let blocking = robigo_rtbuiltins::util::as_bool2(cx, call, args.root(base_idx))?;
    let open = str1_arg(cx, args, base_idx + 1, "open")?;
    let enc = str1_arg(cx, args, base_idx + 2, "encoding")?;
    if enc.len() > 100 {
        return Err(cx.error("invalid 'encoding' argument"));
    }
    let timeout = as_integer_warn(cx, args.root(base_idx + 3))?;
    let nodelay = args
        .get(cx, base_idx + 4)
        .as_vector::<Char<'_>>()
        .is_some_and(|sv| (0..sv.len()).any(|i| sv.get(i).bytes() == b"no-delay"));
    let ncon = next_connection(cx)?;
    let mode = if open.is_empty() { "a+" } else { &open };
    let mut con = Conn::new(
        "sockconn",
        host.as_bytes(),
        mode,
        Imp::Sock(SockConn::new(port, server, serverfd, timeout, nodelay)),
    );
    con.set_blocking(blocking);
    con.set_encname(&enc);
    // GNU R keeps sockets duplex regardless of mode ("rb"/"wb" only select text vs binary).
    con.set_canread(true);
    con.set_canwrite(true);
    publish(cx, ncon, con, "sockconn", out)?;
    if !open.is_empty() {
        checked_open(cx, ncon)?;
        with_conn(cx, ncon as i32, |c| {
            if let Imp::Sock(this) = &mut c.imp {
                this.release_server();
            }
        })?;
    }
    Ok(())
}

/// `socketConnection(host, port, server, blocking, open, encoding, timeout, options)`.
// R: connections.c:do_sockconn (PRIMVAL 0)
pub fn do_sockconn(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "socketConnection", 8, true)?;
    let host = str1_arg(cx, &args, 0, "host")?;
    let port = as_integer_warn(cx, args.root(1))?;
    if port == NA_INTEGER || port < 0 {
        return Err(cx.error("invalid 'port' argument"));
    }
    let server = as_logical(cx, args.get(cx, 2));
    if server == NA_INTEGER {
        return Err(cx.error("invalid 'server' argument"));
    }
    sock_common(cx, call, &host, port, server != 0, None, &args, 3, out)
}

/// `socketAccept(socket, blocking, open, encoding, timeout, options)`.
// R: connections.c:do_sockconn (PRIMVAL 1)
pub fn do_sockaccept(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "socketAccept", 6, true)?;
    let i = conn_number_check(cx, args.root(0), "servsockconn", "socket")?;
    let (port, fd) = with_conn(cx, i, |c| match &c.imp {
        Imp::ServSock(s) => Ok((s.port, s.fd.as_ref().and_then(|f| f.try_clone()))),
        _ => Err("internal connection is not a servsockconn".to_string()),
    })?
    .map_err(|m| cx.error(&m))?;
    if fd.is_none() {
        return Err(cx.error("cannot open the connection"));
    }
    sock_common(cx, call, "localhost", port, true, fd, &args, 1, out)
}

/// `serverSocket(port)`.
// R: connections.c:do_serversocket
pub fn do_serversocket(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "serverSocket", 1, true)?;
    let port = as_integer_warn(cx, args.root(0))?;
    if port == NA_INTEGER || port < 0 {
        return Err(cx.error("invalid 'port' argument"));
    }
    if cfg!(not(any(unix, windows))) {
        return Err(cx.error("socket connections are not available on this system"));
    }
    let Some(fd) = socket_listen(port) else {
        return Err(cx.error(&format!("creation of server socket failed: port {port} cannot be opened")));
    };
    if fd_too_large(&fd) {
        return Err(cx.error(TOO_LARGE));
    }
    let ncon = next_connection(cx)?;
    let mut con = Conn::new("servsockconn", b"localhost", "a+", Imp::ServSock(ServSockConn { port, fd: Some(fd) }));
    con.set_isopen(true);
    con.set_canread(true);
    con.set_canwrite(true);
    publish(cx, ncon, con, "servsockconn", out)
}

/// `sockSelect(socklist, write, timeout)`.
// R: connections.c:do_sockselect
pub fn do_sockselect(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "sockSelect", 3, true)?;
    if cfg!(not(any(unix, windows))) {
        return Err(cx.error("socket connections are not available on this system"));
    }
    let sock_ids: Vec<i32> = {
        let mut ids = Vec::new();
        let res: Result<(), Vec<u8>> = match args.get(cx, 0).as_vector::<robigo_rtcore::Ref<'_>>() {
            Some(lv) if !lv.is_empty() => (0..lv.len()).try_for_each(|k| {
                ids.push(robigo_rtbuiltins::coerce::vector::as_integer(cx, lv.get(k))?.0);
                Ok(())
            }),
            _ => return Err(cx.error("not a list of sockets")),
        };
        if let Err(m) = res {
            return Err(cx.error_bytes(&m));
        }
        ids
    };
    let nsock = sock_ids.len();
    let write_flags: Vec<bool> = match args.get(cx, 1).as_vector::<Lgl>() {
        Some(wv) if wv.len() == nsock => (0..wv.len()).map(|k| wv.get(k).0 != 0).collect(),
        _ => return Err(cx.error("bad write indicators")),
    };
    let timeout = as_real_warn(cx, args.root(2))?;
    let mut fds: Vec<PollFd> = Vec::with_capacity(nsock);
    let mut val = vec![Lgl(0); nsock];
    let mut immediate = false;
    for (k, &con_id) in sock_ids.iter().enumerate() {
        let w = write_flags[k];
        let (pfd, server, buffered_ready) = with_conn(cx, con_id, |c| match &c.imp {
            Imp::Sock(scp) => {
                let ready = !w && scp.pstart < scp.pend;
                Ok((pollfd(scp.fd.as_ref(), w), false, ready))
            }
            Imp::ServSock(s) => Ok((pollfd(s.fd.as_ref(), w), true, false)),
            _ => Err("not a socket connection".to_string()),
        })?
        .map_err(|m| cx.error(&m))?;
        if buffered_ready {
            val[k] = Lgl(1);
            immediate = true;
        }
        if server && w {
            cx.warning("a server socket connection cannot be writeable")?;
        }
        if pollfd_too_large(&pfd) && !immediate {
            return Err(cx.error(TOO_LARGE));
        }
        fds.push(pfd);
    }
    if !immediate {
        match socket_poll_intr(&mut fds, timeout, &mut || cx.take_user_interrupt()) {
            Ok(true) => {
                for (v, f) in val.iter_mut().zip(&fds) {
                    *v = Lgl(i32::from(pollfd_ready(f)));
                }
            }
            Err(e) if e == EINTR => return Err(crate::conditions::onintr_no_resume(cx)),
            Ok(false) | Err(_) => {}
        }
    }
    cx.build(out, |cx| Ok(cx.alloc_copy(&val)?.finish().into()))
}

/// `socketTimeout(socket, timeout)`.
// R: connections.c:do_socktimeout
pub fn do_socktimeout(cx: &mut Cx, call: Root<'_>, args: Args<'_>, _env: Root<'_>, out: Out<'_>) -> RResult<()> {
    crate::prims::check_arity(cx, call, args.len(), "socketTimeout", 2, true)?;
    if !robigo_rtbuiltins::attrib::inherits(args.get(cx, 0), b"sockconn") {
        return Err(cx.error("invalid 'socket' argument"));
    }
    let i = match robigo_rtbuiltins::coerce::vector::as_integer(cx, args.get(cx, 0)) {
        Ok((v, _)) => v,
        Err(m) => return Err(cx.error_bytes(&m)),
    };
    let tnew = as_integer_warn(cx, args.root(1))?;
    let told = with_conn(cx, i, |c| match &mut c.imp {
        Imp::Sock(scon) => {
            let old = scon.timeout;
            if tnew == NA_INTEGER {
                return Err("invalid 'timeout' argument".to_string());
            }
            if tnew >= 0 {
                scon.timeout = tnew;
            }
            Ok(old)
        }
        _ => Err("invalid 'socket' argument".to_string()),
    })?
    .map_err(|m| cx.error(&m))?;
    cx.build_scalar(out, told)
}
