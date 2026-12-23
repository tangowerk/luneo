//! The main loop: Ethernet, DHCP, picture packets, status.
//!
//! No pairing yet: any host in the network can send a picture.

use crate::{audio::Audio, display::Display, eth::Ethernet, global::Global, led, load::Loader, ota::Ota, picture::Picture, println, restart::{self, Start}, status::{self, Status}, time, uart};
use luneo_beam_proto::{MAX_PACKET, PORT, Packet, VSYNC_LEN, Vsync};
use smoltcp::iface::{Config, Interface, PollIngressSingleResult, SocketSet, SocketStorage};
use smoltcp::socket::{dhcpv4, tcp, udp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{DhcpOption, EthernetAddress, IpAddress, IpCidr};

static TCP_RX: Global<[u8; 65535]> = Global::new([0; 65535]);
static TCP_TX: Global<[u8; 4096]> = Global::new([0; 4096]);

const HOST_NAME: DhcpOption = DhcpOption { kind: 12, data: status::NAME.as_bytes() };
const LINK_CHECK_US: u64 = 250_000;
/// A sender that is silent for this long gets no more vsync reports.
const SENDER_TIMEOUT_US: u64 = 1_000_000;

/// # Safety
/// Once.
pub unsafe fn run(mut eth: Ethernet, mac: [u8; 6], mut display: Display, boot: Start) -> ! {
    // SAFETY: the caller calls once.
    let (mut picture, mut audio) = unsafe { (Picture::new(), Audio::new()) };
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
    // SAFETY: the caller calls once.
    let (tcp_rx, tcp_tx) = unsafe { (TCP_RX.get(), TCP_TX.get()) };
    let tcp = tcp::Socket::new(tcp::SocketBuffer::new(&mut tcp_rx[..]), tcp::SocketBuffer::new(&mut tcp_tx[..]));
    let mut storage = [SocketStorage::EMPTY; 3];
    let mut sockets = SocketSet::new(&mut storage[..]);
    let socket = sockets.add(socket);
    let dhcp = sockets.add(dhcp);
    let tcp = sockets.add(tcp);
    let mut ota = Ota::new(boot);

    let mut loader = Loader::new(boot.tree);
    let start = time::micros();
    let mut next_link_check = 0;
    let mut sender = None;
    let (mut shown_ready, mut least_ready, mut repeated, mut period_ns) = (0, u32::MAX, 0, 0);
    let mut status = Status::new();
    let mut seconds = 0;
    let mut discarded = eth.discarded();
    let mut dropped = 0;
    let mut audio_missing = 0;
    let mut longest = 0;
    let mut last_turn = time::micros();
    loop {
        let turn = time::micros();
        longest = longest.max(turn - last_turn);
        last_turn = turn;
        // A bounded number of frames, so the rest gets its turn under full load.
        for _ in 0..16 {
            match interface.poll_ingress_single(now(), &mut eth, &mut sockets) {
                PollIngressSingleResult::None => break,
                PollIngressSingleResult::PacketProcessed => {}
                PollIngressSingleResult::SocketStateChanged => {
                    let socket = sockets.get_mut::<udp::Socket>(socket);
                    while let Ok((data, from)) = socket.recv() {
                        // The display belongs to one sender until that one is silent.
                        let only = sender.map(|(_, session, _)| session);
                        picture.count(data.len());
                        let packet = Packet::parse(data);
                        let sound = matches!(packet, Ok(Packet::Audio(_)));
                        if let Some(session) = picture.packet(packet, only, &mut display, &mut audio) {
                            if only.is_none()
                                && let (IpAddress::Ipv4(ip), Some(own)) = (from.endpoint.addr, interface.ipv4_addr())
                            {
                                eth.introduce(ip.octets(), (mac, own.octets()));
                            }
                            // Sound may come from another port, but the reports go to the picture's.
                            let endpoint = sender.filter(|_| sound).map_or(from.endpoint, |(endpoint, ..)| endpoint);
                            sender = Some((endpoint, session, time::micros()));
                            let IpAddress::Ipv4(ip) = from.endpoint.addr;
                            status.sender(ip, &mut audio);
                        }
                    }
                }
            }
        }
        audio.poll();
        if let Some(vsync) = display.vsync() {
            let page = picture.page(vsync.page);
            let ready = core::mem::replace(&mut shown_ready, page.ready_us) != page.ready_us && page.ready_us > 0;
            let ready_us = if ready { vsync.time_us.saturating_sub(page.ready_us) as u32 } else { 0 };
            sender = sender.filter(|(_, _, heard)| time::micros() - heard < SENDER_TIMEOUT_US);
            if let Some((endpoint, session, _)) = sender {
                if ready {
                    least_ready = least_ready.min(ready_us);
                } else {
                    repeated += 1;
                }
                let report = Vsync {
                    session,
                    seq: vsync.seq,
                    time_us: vsync.time_us,
                    period_ns: vsync.period_ns,
                    shown_frame: page.frame,
                    missing_lines: page.missing,
                    mode: display.mode(),
                    lower_field: vsync.lower_field,
                    ready_us,
                    audio: audio.report(),
                };
                let mut packet = [0; VSYNC_LEN];
                if report.write(&mut packet).is_ok() {
                    let _ = sockets.get_mut::<udp::Socket>(socket).send_slice(&packet, endpoint);
                }
            }
            period_ns = vsync.period_ns;
            if sender.is_none() {
                status.vsync(vsync.seq, &display, &mut audio, eth.link().map(|l| l.mbit), interface.ipv4_addr());
            }
        }
        status.poll(&mut display, &mut picture, &audio);
        ota.poll(sockets.get_mut::<tcp::Socket>(tcp), PORT, &mut audio);
        ota.trial(interface.ipv4_addr().is_some(), &mut audio);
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
            restart::watchdog();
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
            let frames = status.take_frames();
            if seconds <= 3 || seconds.is_multiple_of(60) {
                println!("up {seconds} s, start screen {frames} frames/s, longest turn {longest} us");
            }
            if interface.ipv4_addr().is_none() && seconds.is_multiple_of(10) {
                eth.log_counters();
            }
            let s = picture.take_stats();
            if audio.missing() != audio_missing {
                println!("audio: {} samples came too late or never", audio.missing().wrapping_sub(audio_missing));
                audio_missing = audio.missing();
            }
            let (lost, given_up) = (eth.discarded().wrapping_sub(discarded), picture.dropped() - dropped);
            (discarded, dropped) = (eth.discarded(), picture.dropped());
            if s.packets > 0 || lost > 0 {
                println!(
                    "picture: {} frames, {} torn, {} skipped, {repeated} repeated, ready {} us before vsync, period {period_ns} ns; \
                     {} packets, {} kbit; blocks incomplete {given_up}, discarded {lost}, longest turn {longest} us, foreign {}, bad {}",
                    s.frames, s.torn, s.skipped, if least_ready == u32::MAX { 0 } else { least_ready },
                    s.packets, s.bytes / 125, s.foreign, s.bad
                );
                (least_ready, repeated) = (u32::MAX, 0);
            }
            longest = 0;
        }
        uart::poll();
        loader.poll();
    }
}
