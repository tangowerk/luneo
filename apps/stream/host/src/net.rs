//! Who may talk to the host: the local network and Tailscale only (SPEC B-183, no UPnP). And how devices find it.

use std::net::IpAddr;
use std::process::{Child, Command, Stdio};

/// The host's IPv4 addresses a device can reach (no loopback): LAN and Tailscale.
pub fn addresses() -> Vec<String> {
    if std::env::var_os("LUNEO_GUEST").is_some() {
        return vec!["127.0.0.1 (guest desktop)".into()];
    }
    let mut v = Vec::new();
    let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list we walk read-only and free once.
    unsafe {
        if libc::getifaddrs(&mut ifa) != 0 {
            return v;
        }
        let mut p = ifa;
        while !p.is_null() {
            let a = (*p).ifa_addr;
            if !a.is_null() && (*a).sa_family as i32 == libc::AF_INET {
                let sin = &*(a as *const libc::sockaddr_in);
                let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !ip.is_loopback() && !v.contains(&ip.to_string()) {
                    v.push(ip.to_string());
                }
            }
            p = (*p).ifa_next;
        }
        libc::freeifaddrs(ifa);
    }
    v
}

/// Runs `f` when an IPv4 address came or went (the kernel says so: nothing polls).
pub fn on_change(f: impl Fn() + Send + 'static) {
    let wait = move || {
        // SAFETY: a netlink socket of our own, a zeroed address of the right type, reads into a local buffer.
        unsafe {
            let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE);
            let mut a: libc::sockaddr_nl = std::mem::zeroed();
            a.nl_family = libc::AF_NETLINK as u16;
            a.nl_groups = libc::RTMGRP_IPV4_IFADDR as u32;
            if fd < 0 || libc::bind(fd, (&raw const a).cast(), size_of::<libc::sockaddr_nl>() as u32) != 0 {
                return;
            }
            let mut b = [0u8; 4096];
            let mut last = addresses();
            while libc::recv(fd, b.as_mut_ptr().cast(), b.len(), 0) > 0 {
                // A lease renewed says so too.
                let now = addresses();
                if now != last {
                    last = now;
                    f();
                }
            }
        }
    };
    let _ = std::thread::Builder::new().name("addresses".into()).spawn(wait);
}

/// mDNS: `_nvstream._tcp` through Avahi when it is installed; without it devices add the host by its address. From the
/// main thread: the announcement ends with the thread that started it.
pub fn announce(name: &str) -> Option<Child> {
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new("avahi-publish-service");
    cmd.args([name, "_nvstream._tcp", "47989"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    };
    cmd.spawn().map_err(|e| eprintln!("luneo-stream: avahi-publish-service: {e}")).ok()
}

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
