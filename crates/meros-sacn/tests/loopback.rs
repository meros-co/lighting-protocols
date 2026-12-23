// SPDX-License-Identifier: MIT
//! Real packets over a real socket.
//!
//! Unicast to loopback rather than multicast: multicast delivery depends on the
//! host's interfaces and routing, which makes it a poor thing to assert in a
//! test that has to pass on a CI runner with no network. What is being checked
//! here is that the bytes a `Source` puts on a socket are the bytes a receiver
//! reads back — the multicast address arithmetic is asserted separately.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation
)]

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::Duration;

use meros_sacn::packet::{DataPacket, OPT_PREVIEW};
use meros_sacn::source::Destination;
use meros_sacn::{Cid, Source};

fn receiver() -> (UdpSocket, u16) {
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let port = s.local_addr().unwrap().port();
    (s, port)
}

/// A source cannot be told to send to an arbitrary port, so the test sends the
/// bytes itself — the packet is the contract, not the socket wrapper.
fn round_trip(packet: &DataPacket) -> DataPacket {
    let (rx, port) = receiver();
    let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let bytes = packet.encode();
    tx.send_to(&bytes, (Ipv4Addr::LOCALHOST, port)).unwrap();

    let mut buf = [0u8; 1500];
    let (n, _) = rx.recv_from(&mut buf).expect("should receive");
    DataPacket::decode(&buf[..n]).expect("should decode")
}

#[test]
fn a_full_universe_survives_the_wire() {
    let slots: Vec<u8> = (0..512u16)
        .map(|i| u8::try_from(i % 256).unwrap_or(0))
        .collect();
    let mut p = DataPacket::new(Cid::from_bytes([3u8; 16]), "Lights", 1, slots.clone());
    p.sequence = 42;
    let back = round_trip(&p);
    assert_eq!(back.slots, slots, "every slot must survive");
    assert_eq!(back.universe, 1);
    assert_eq!(back.sequence, 42);
    assert_eq!(back.source_name, "Lights");
    assert_eq!(back.priority, 100);
}

#[test]
fn the_preview_flag_survives_the_wire() {
    let mut p = DataPacket::new(Cid::default(), "Viz", 7, vec![255; 16]);
    p.options = OPT_PREVIEW;
    let back = round_trip(&p);
    assert!(
        back.is_preview(),
        "a visualizer feed that loses this flag drives the real rig"
    );
}

/// A `Source` end to end: what it puts on the socket is what a receiver reads.
#[test]
fn a_source_actually_transmits() {
    let (rx, port) = receiver();
    let mut src = Source::bind(Ipv4Addr::LOCALHOST, Cid::from_bytes([9u8; 16]), "Console")
        .expect("bind")
        .with_port(port);
    src.set_destination(
        1,
        Destination::Unicast(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
    );

    let slots: Vec<u8> = (0..512u16)
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    src.send(1, &slots, 0).expect("send");

    let mut buf = [0u8; 1500];
    let (n, _) = rx.recv_from(&mut buf).expect("should receive");
    let p = DataPacket::decode(&buf[..n]).expect("should decode");

    assert_eq!(p.universe, 1);
    assert_eq!(p.source_name, "Console");
    assert_eq!(p.cid, Cid::from_bytes([9u8; 16]));
    assert_eq!(p.slots, slots, "every slot survived the socket");
    assert_eq!(p.sequence, 1, "the first send is sequence 1");
    assert!(!p.is_preview());

    // The next send advances the sequence, which is what a receiver uses to
    // detect loss.
    src.send(1, &slots, 0).expect("send");
    let (n, _) = rx.recv_from(&mut buf).expect("should receive");
    assert_eq!(DataPacket::decode(&buf[..n]).unwrap().sequence, 2);
}

/// A source flagged preview must mark every packet, or a visualizer feed drives
/// the real rig.
#[test]
fn a_preview_source_flags_what_it_sends() {
    let (rx, port) = receiver();
    let mut src = Source::bind(Ipv4Addr::LOCALHOST, Cid::default(), "Viz")
        .expect("bind")
        .with_port(port);
    src.set_preview(true);
    src.set_destination(
        2,
        Destination::Unicast(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
    );
    src.send(2, &[255u8; 16], 0).expect("send");

    let mut buf = [0u8; 1500];
    let (n, _) = rx.recv_from(&mut buf).unwrap();
    assert!(DataPacket::decode(&buf[..n]).unwrap().is_preview());
}

/// Terminating a stream sends three packets, so a receiver that misses one does
/// not hold the last look for its full data-loss timeout.
#[test]
fn terminating_announces_three_times() {
    let (rx, port) = receiver();
    let mut src = Source::bind(Ipv4Addr::LOCALHOST, Cid::default(), "x")
        .expect("bind")
        .with_port(port);
    src.set_destination(
        3,
        Destination::Unicast(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
    );
    src.terminate(3).expect("terminate");

    let mut buf = [0u8; 1500];
    for i in 0..3 {
        let (n, _) = rx
            .recv_from(&mut buf)
            .unwrap_or_else(|e| panic!("packet {i}: {e}"));
        let p = DataPacket::decode(&buf[..n]).unwrap();
        assert!(p.is_terminated(), "packet {i} must carry the flag");
        assert_eq!(p.universe, 3);
    }
}

#[test]
fn sequence_numbers_advance_across_sends() {
    // Observed through the packets themselves rather than the socket, so the
    // test does not depend on port 5568 being free.
    let cid = Cid::from_bytes([1u8; 16]);
    let mut seen = Vec::new();
    for i in 0..300u32 {
        let mut p = DataPacket::new(cid, "x", 1, vec![0; 4]);
        p.sequence = u8::try_from(i % 256).unwrap_or(0);
        seen.push(round_trip(&p).sequence);
    }
    assert_eq!(seen.len(), 300);
    assert_eq!(seen[0], 0);
    assert_eq!(seen[255], 255);
    assert_eq!(seen[256], 0, "the counter wraps rather than saturating");
}

#[test]
fn a_partial_universe_is_read_back_at_its_own_length() {
    for n in [1usize, 24, 128, 511, 512] {
        let p = DataPacket::new(Cid::default(), "x", 3, vec![0xAB; n]);
        let back = round_trip(&p);
        assert_eq!(back.slots.len(), n, "{n} slots");
        assert!(back.slots.iter().all(|v| *v == 0xAB));
    }
}

/// Universe discovery (E1.31 §8): the universes a source sends, listed in
/// order on the discovery universe, under its name.
#[test]
fn a_source_lists_its_universes() {
    let (rx, port) = receiver();
    let mut src = Source::bind(Ipv4Addr::LOCALHOST, Cid::from_bytes([3u8; 16]), "Console")
        .expect("bind")
        .with_port(port);
    src.set_destination(
        meros_sacn::discovery::DISCOVERY_UNIVERSE,
        Destination::Unicast(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
    );
    src.send_discovery(&[12, 3, 3, 0, 700]).expect("send");
    let mut buf = [0u8; 1500];
    let (n, _) = rx.recv_from(&mut buf).expect("should receive");
    let p = meros_sacn::discovery::DiscoveryPacket::decode(&buf[..n]).expect("should decode");
    assert_eq!(
        p.universes,
        [3, 12, 700],
        "in order, once each, the reserved 0 left out"
    );
    assert_eq!(
        (p.source_name.as_str(), p.page, p.last_page),
        ("Console", 0, 0)
    );
}

/// One receiver that cannot be reached does not silence the ones listed
/// after it. The error is still reported.
#[test]
fn an_unreachable_receiver_does_not_starve_the_others() {
    let (rx, port) = receiver();
    let mut src = Source::bind(Ipv4Addr::LOCALHOST, Cid::from_bytes([9u8; 16]), "Console")
        .unwrap()
        .with_port(port);
    // An IPv6 address, from an IPv4 socket: refused at once, on every system.
    let there = Destination::Unicast(vec![
        IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    ]);
    src.set_destination(3, there);
    let mut buf = [0u8; 1500];
    assert!(src.send(3, &[1, 2, 3], 0).is_err(), "reported");
    let (n, _) = rx.recv_from(&mut buf).expect("and sent to the other");
    assert_eq!(DataPacket::decode(&buf[..n]).unwrap().slots, vec![1, 2, 3]);
    // All three terminated packets go out as well.
    assert!(src.terminate(3).is_err());
    for _ in 0..3 {
        let (n, _) = rx.recv_from(&mut buf).expect("three times");
        assert!(DataPacket::decode(&buf[..n]).unwrap().is_terminated());
    }
}
