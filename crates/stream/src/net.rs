//! Who may talk to the host: the local network and Tailscale only (SPEC B-183, no UPnP).

use std::net::IpAddr;

/// Private, link-local and loopback addresses, and Tailscale's (100.64.0.0/10, fd7a:115c:a1e0::/48).
pub fn allowed(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_private() || a.is_loopback() || a.is_link_local() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            a.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_tailscale_only() {
        for ok in ["192.168.1.20", "10.0.0.5", "172.20.1.1", "127.0.0.1", "100.101.102.103", "169.254.3.4", "fe80::1", "fd7a:115c:a1e0::1", "::ffff:192.168.1.2"] {
            assert!(allowed(ok.parse().unwrap()), "{ok}");
        }
        for no in ["8.8.8.8", "100.128.0.1", "172.32.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!allowed(no.parse().unwrap()), "{no}");
        }
    }
}
