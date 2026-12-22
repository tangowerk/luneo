//! The main loop: Ethernet, DHCP, picture packets, status.
//!
//! No pairing yet: any host in the network can send a picture.

use crate::{eth::Ethernet, fb::Framebuffer, global::Global, led, load::Loader, picture::Picture, println, time, uart};
use luneo_beam_proto::{MAX_PACKET, PORT};
use smoltcp::iface::{Config, Interface, PollIngressSingleResult, SocketSet, SocketStorage};
use smoltcp::socket::{dhcpv4, udp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{DhcpOption, EthernetAddress, IpCidr};

static PICTURE: Global<Picture> = Global::new(Picture::new());

const HOST_NAME: DhcpOption = DhcpOption { kind: 12, data: b"luneo-beam" };
const LINK_CHECK_US: u64 = 250_000;

/// # Safety
/// Once.
pub unsafe fn run(mut eth: Ethernet, mac: [u8; 6], fb: &mut Framebuffer) -> ! {
    // SAFETY: the caller calls once.
    let picture = unsafe { PICTURE.get() };
    let now = || Instant::from_micros(time::micros() as i64);

    let mut config = Config::new(EthernetAddress(mac).into());
    config.random_seed = time::micros() ^ u64::from_be_bytes([0, 0, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]]);
    let mut interface = Interface::new(config, &mut eth, now());

    // Emptied after every frame, so few packets fit in it on purpose.
    let (mut rx_meta, mut tx_meta) = ([udp::PacketMetadata::EMPTY; 4], [udp::PacketMetadata::EMPTY; 4]);
    let (mut rx_data, mut tx_data) = ([0; 4 * MAX_PACKET], [0; MAX_PACKET]);
    let mut socket = udp::Socket::new(
        udp::PacketBuffer::new(&mut rx_meta[..], &mut rx_data[..]),
        udp::PacketBuffer::new(&mut tx_meta[..], &mut tx_data[..]),
    );
    socket.bind(PORT).expect("a valid port");
    let options = [HOST_NAME];
    let mut dhcp = dhcpv4::Socket::new();
    dhcp.set_outgoing_options(&options);
    // A switch may drop the first request right after the link came up, and the default is to wait 10 s.
    let mut retry = dhcp.get_retry_config();
    retry.discover_timeout = Duration::from_secs(2);
    dhcp.set_retry_config(retry);
    let mut storage = [SocketStorage::EMPTY; 2];
    let mut sockets = SocketSet::new(&mut storage[..]);
    let socket = sockets.add(socket);
    let dhcp = sockets.add(dhcp);

    let mut loader = Loader::new();
    let start = time::micros();
    let mut next_link_check = 0;
    let mut seconds = 0;
    let mut discarded = eth.discarded();
    let mut dropped = 0;
    loop {
        // A bounded number of frames, so the rest gets its turn under full load.
        for _ in 0..64 {
            match interface.poll_ingress_single(now(), &mut eth, &mut sockets) {
                PollIngressSingleResult::None => break,
                PollIngressSingleResult::PacketProcessed => {}
                PollIngressSingleResult::SocketStateChanged => {
                    let socket = sockets.get_mut::<udp::Socket>(socket);
                    while let Ok((data, _)) = socket.recv() {
                        picture.packet(data, fb);
                    }
                }
            }
        }
        interface.poll_maintenance(now());
        interface.poll_egress(now(), &mut eth, &mut sockets);

        match sockets.get_mut::<dhcpv4::Socket>(dhcp).poll() {
            None => {}
            Some(dhcpv4::Event::Configured(lease)) => {
                println!("address {} port {PORT}, {} ms after the start", lease.address, time::micros() / 1000 - start / 1000);
                interface.update_ip_addrs(|a| {
                    a.clear();
                    let _ = a.push(IpCidr::Ipv4(lease.address));
                });
                interface.routes_mut().remove_default_ipv4_route();
                if let Some(router) = lease.router {
                    let _ = interface.routes_mut().add_default_ipv4_route(router);
                }
            }
            Some(dhcpv4::Event::Deconfigured) => {
                interface.update_ip_addrs(|a| a.clear());
                interface.routes_mut().remove_default_ipv4_route();
            }
        }

        let up = time::micros() - start;
        if up >= next_link_check {
            next_link_check = up + LINK_CHECK_US;
            if eth.update_link() {
                match eth.link() {
                    Some(l) => println!("link {} Mbit/s{}", l.mbit, if l.full_duplex { "" } else { " half duplex" }),
                    None => println!("link down"),
                }
                // Maybe another network: ask again.
                sockets.get_mut::<dhcpv4::Socket>(dhcp).reset();
            }
        }
        led::set(up / 500_000 % 2 == 1);
        if up / 1_000_000 > seconds {
            seconds = up / 1_000_000;
            if seconds <= 3 || seconds.is_multiple_of(60) {
                println!("up {seconds} s");
            }
            if interface.ipv4_addr().is_none() && seconds.is_multiple_of(10) {
                eth.log_counters();
            }
            let s = picture.take_stats();
            let (lost, given_up) = (eth.discarded().wrapping_sub(discarded), picture.dropped() - dropped);
            (discarded, dropped) = (eth.discarded(), picture.dropped());
            if s.packets > 0 || lost > 0 {
                println!(
                    "picture: {} frames, {} blocks, {} packets, {} kbit; incomplete {given_up}, discarded {lost}, bad {}",
                    s.frames, s.blocks, s.packets, s.bytes / 125, s.bad
                );
            }
        }
        uart::poll();
        loader.poll();
    }
}
