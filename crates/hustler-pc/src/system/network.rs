//! The network the game does not get (docs/PC_SYSTEM.md, "The network"): it stays on this computer.
//!
//! Nothing it needs is out there. What it would send are reports about crashes and about how it is played. So it has no sockets and no
//! connections; the questions about names it can have answered are those this computer answers itself.
use std::ffi::{CStr, c_char};
use std::net::IpAddr;

use windows_sys::Win32::Foundation::SetLastError;
use windows_sys::Win32::Networking::WinSock::{
    ADDRINFOA, WSAENETDOWN, WSAHOST_NOT_FOUND, WSASetLastError, freeaddrinfo, getaddrinfo, gethostname, htons, inet_addr,
};
use windows_sys::Win32::Networking::WinSock::{WSAGetLastError, WSAStartup, __WSAFDIsSet};

use super::imports::Ours;

const SOCKETS: &str = "WS2_32.dll";
const REQUESTS: &str = "WINHTTP.dll";

pub(super) fn imports() -> Vec<Ours> {
    // By their numbers: accept, bind, closesocket, connect, getsockname, getsockopt, ioctlsocket, listen, recv, recvfrom, select, send, sendto,
    // setsockopt, shutdown, socket.
    const REFUSED: [&str; 16] = ["#1", "#2", "#3", "#4", "#6", "#7", "#10", "#13", "#16", "#17", "#18", "#19", "#20", "#21", "#22", "#23"];
    const NOT_SENT: [&str; 15] = [
        "WinHttpAddRequestHeaders",
        "WinHttpCloseHandle",
        "WinHttpConnect",
        "WinHttpCrackUrl",
        "WinHttpOpen",
        "WinHttpOpenRequest",
        "WinHttpQueryDataAvailable",
        "WinHttpQueryHeaders",
        "WinHttpReadData",
        "WinHttpReceiveResponse",
        "WinHttpSendRequest",
        "WinHttpSetOption",
        "WinHttpSetStatusCallback",
        "WinHttpSetTimeouts",
        "WinHttpWriteData",
    ];
    let refused = REFUSED.map(|number| (SOCKETS, number, refused as *const () as usize));
    let not_sent = NOT_SENT.map(|name| (REQUESTS, name, not_sent as *const () as usize));
    let rest = [
        ("#52", nobody as *const () as usize),
        ("getaddrinfo", addresses as *const () as usize),
        // What goes nowhere is Windows': htons, inet_addr, gethostname, WSAGetLastError, WSAStartup, __WSAFDIsSet, freeaddrinfo.
        ("#9", htons as *const () as usize),
        ("#11", inet_addr as *const () as usize),
        ("#57", gethostname as *const () as usize),
        ("#111", WSAGetLastError as *const () as usize),
        ("#115", WSAStartup as *const () as usize),
        ("#151", __WSAFDIsSet as *const () as usize),
        ("freeaddrinfo", freeaddrinfo as *const () as usize),
    ];
    refused.into_iter().chain(not_sent).chain(rest.map(|(name, at)| (SOCKETS, name, at))).collect()
}

/// (Each of them says so with -1, be it a number or a socket.)
extern "system" fn refused() -> isize {
    // SAFETY: the thread's own word.
    unsafe { WSASetLastError(WSAENETDOWN) };
    -1
}

/// `gethostbyname`.
extern "system" fn nobody() -> usize {
    // SAFETY: as above.
    unsafe { WSASetLastError(WSAHOST_NOT_FOUND) };
    0
}

extern "system" fn not_sent() -> usize {
    const CANNOT_CONNECT: u32 = 12029;
    // SAFETY: as above.
    unsafe { SetLastError(CANNOT_CONNECT) };
    0
}

/// Whether this computer knows the address without asking anybody.
fn known_here(name: Option<&str>) -> bool {
    name.is_none_or(|name| name.is_empty() || name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok())
}

extern "system" fn addresses(name: *const c_char, service: *const c_char, hints: *const ADDRINFOA, out: *mut *mut ADDRINFOA) -> i32 {
    // SAFETY: nothing, or a text with an end.
    let asked = (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_string_lossy());
    if !known_here(asked.as_deref()) {
        return WSAHOST_NOT_FOUND;
    }
    // SAFETY: as the game asked.
    unsafe { getaddrinfo(name.cast(), service.cast(), hints, out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_computers_names_are_looked_up() {
        assert!(known_here(None) && known_here(Some("")) && known_here(Some("LocalHost")) && known_here(Some("127.0.0.1")) && known_here(Some("::1")));
        assert!(!known_here(Some("example.org")) && !known_here(Some("DESKTOP")));
        let mut out = std::ptr::null_mut();
        assert_eq!(addresses(c"example.org".as_ptr(), std::ptr::null(), std::ptr::null(), &mut out), WSAHOST_NOT_FOUND);
        assert!(out.is_null());
    }

    #[test]
    fn everything_else_fails_and_says_why() {
        assert_eq!(refused(), -1);
        // SAFETY: the thread's own word.
        assert_eq!(unsafe { WSAGetLastError() }, WSAENETDOWN);
        assert_eq!((nobody(), not_sent()), (0, 0));
    }
}
