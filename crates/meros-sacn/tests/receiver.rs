// SPDX-License-Identifier: MIT
//! Receiving sACN: classification, sequence tracking, preview, termination,
//! per-slot priority, sync, universe discovery and the source table.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unnecessary_wraps
)]

use std::net::{IpAddr, Ipv4Addr};

use meros_sacn::discovery::{self, DiscoveryPacket};
use meros_sacn::packet::{OPT_PREVIEW, OPT_TERMINATED};
use meros_sacn::receiver::SOURCE_GONE;
use meros_sacn::{Cid, DataPacket, Received, Receiver, SyncPacket};

fn cid(n: u8) -> Cid {
    Cid::from_bytes([n; 16])
}

fn ip(last: u8) -> Option<IpAddr> {
    Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)))
}

fn packet(from: u8, universe: u16, sequence: u8, value: u8) -> DataPacket {
    let mut p = DataPacket::new(
        cid(from),
        &format!("Desk {from}"),
        universe,
        vec![value; 512],
    );
    p.sequence = sequence;
    p
}

fn levels(r: &Received) -> Option<u8> {
    match r {
        Received::Levels { slots, .. } => slots.first().copied(),
        _ => None,
    }
}

/// Not-sACN is counted and moves on; broken sACN is a fault.
#[test]
fn classification_comes_first() {
    let mut rx = Receiver::default();
    assert_eq!(
        rx.datagram(0.0, ip(1), b"GET / HTTP/1.1\r\n"),
        Received::NotSacn
    );
    assert_eq!(rx.datagram(0.0, ip(1), &[]), Received::NotSacn);
    let mut broken = packet(1, 1, 0, 0).encode();
    broken[18..22].copy_from_slice(&[0, 0, 0, 9]);
    assert!(matches!(
        rx.datagram(0.0, ip(1), &broken),
        Received::Malformed(_)
    ));
    let mut short = packet(1, 1, 0, 0).encode();
    short.truncate(60);
    assert!(matches!(
        rx.datagram(0.0, ip(1), &short),
        Received::Malformed(_)
    ));
    assert_eq!((rx.not_sacn, rx.malformed), (2, 2));

    // Our own packets, looped back, are recognized as ours.
    rx.own = Some(cid(9));
    assert_eq!(
        rx.datagram(0.0, ip(9), &packet(9, 1, 0, 0).encode()),
        Received::Own
    );
}

/// Sequence numbers per source and universe, across the wrap; stragglers and
/// duplicates dropped and counted; a stream that went away starts afresh.
#[test]
fn sequence_numbers_per_stream() {
    let mut rx = Receiver::default();
    let mut t = 0.0;
    let mut accepted = 0;
    for i in 0..600_u32 {
        let seq = u8::try_from(i % 256).unwrap();
        if levels(&rx.datagram(t, ip(1), &packet(1, 1, seq, 1).encode())).is_some() {
            accepted += 1;
        }
        t += 1.0 / 44.0;
    }
    assert_eq!(accepted, 600, "no frame lost at the wrap");
    // A duplicate and a straggler, then a jump forward.
    assert_eq!(
        rx.datagram(t, ip(1), &packet(1, 1, 87, 1).encode()),
        Received::OutOfOrder
    );
    assert_eq!(
        rx.datagram(t, ip(1), &packet(1, 1, 80, 1).encode()),
        Received::OutOfOrder
    );
    assert!(levels(&rx.datagram(t, ip(1), &packet(1, 1, 120, 2).encode())).is_some());
    // Another universe from the same source keeps its own count.
    assert!(levels(&rx.datagram(t, ip(1), &packet(1, 2, 5, 3).encode())).is_some());
    // After the loss timeout any sequence starts the stream again — even one
    // that would otherwise be a duplicate.
    assert!(levels(&rx.datagram(t + 3.0, ip(1), &packet(1, 1, 120, 4).encode())).is_some());
    let s = rx.sources().next().unwrap();
    assert_eq!(s.dropped, 2);
}

/// Preview data is for visualizers; a terminated stream ends at once.
#[test]
fn preview_and_termination() {
    let mut rx = Receiver::default();
    let mut p = packet(1, 1, 0, 9);
    p.options = OPT_PREVIEW;
    assert_eq!(rx.datagram(0.0, ip(1), &p.encode()), Received::Preview);
    rx.accept_preview = true;
    assert_eq!(levels(&rx.datagram(0.0, ip(1), &p.encode())), Some(9));

    let mut rx = Receiver::default();
    rx.datagram(0.0, ip(1), &packet(1, 7, 0, 5).encode());
    assert_eq!(rx.sources_on(7, 0.1).len(), 1);
    let mut end = packet(1, 7, 1, 5);
    end.options = OPT_TERMINATED;
    assert_eq!(
        rx.datagram(0.1, ip(1), &end.encode()),
        Received::Terminated {
            cid: cid(1),
            universe: 7
        }
    );
    assert!(
        rx.sources_on(7, 0.2).is_empty(),
        "gone at once, not after 2.5 s"
    );
}

/// Per-slot priority arrives as its own start code; sync releases a sync
/// universe; streams time out once.
#[test]
fn slot_priority_sync_and_timeout() {
    let mut rx = Receiver::default();
    let mut p = packet(1, 1, 0, 150);
    p.start_code = 0xDD;
    assert_eq!(
        rx.datagram(0.0, ip(1), &p.encode()),
        Received::SlotPriority {
            cid: cid(1),
            universe: 1,
            priorities: vec![150; 512]
        }
    );
    assert_eq!(
        rx.sources().next().unwrap().priority,
        0,
        "0xDD is not a level packet"
    );
    let mut d = packet(1, 1, 1, 7);
    d.sync_address = 300;
    d.priority = 120;
    assert!(matches!(
        rx.datagram(0.0, ip(1), &d.encode()),
        Received::Levels {
            sync_address: 300,
            priority: 120,
            ..
        }
    ));
    let sync = SyncPacket {
        cid: cid(1),
        sequence: 0,
        sync_address: 300,
    };
    assert_eq!(
        rx.datagram(0.0, ip(1), &sync.encode()),
        Received::Sync {
            cid: cid(1),
            sync_address: 300
        }
    );
    assert!(rx.expire(2.0).is_empty());
    assert_eq!(rx.expire(3.0), vec![(cid(1), 1)]);
    assert!(rx.expire(4.0).is_empty(), "once");
}

/// Who else is sending a universe: address, name, CID, priority — priority
/// zero included — and not us.
#[test]
fn foreign_sources_are_identified() {
    let mut rx = Receiver::default();
    rx.own = Some(cid(9));
    rx.datagram(0.0, ip(9), &packet(9, 4, 0, 1).encode());
    let mut other = packet(2, 4, 0, 1);
    other.priority = 150;
    rx.datagram(0.0, ip(22), &other.encode());
    let mut silent = packet(3, 4, 0, 1);
    silent.priority = 0;
    rx.datagram(0.0, ip(33), &silent.encode());
    rx.datagram(0.0, ip(44), &packet(4, 5, 0, 1).encode());

    let on4 = rx.sources_on(4, 1.0);
    let seen: Vec<(Option<IpAddr>, &str, Cid, u8)> = on4
        .iter()
        .map(|s| (s.address, s.name.as_str(), s.cid, s.priority))
        .collect();
    assert_eq!(
        seen,
        vec![
            (ip(22), "Desk 2", cid(2), 150),
            (ip(33), "Desk 3", cid(3), 0)
        ]
    );
    assert!(rx.sources_on(4, 10.0).is_empty(), "silent past the timeout");
    assert_eq!(rx.sources().count(), 3, "our own is never listed");

    // A source that moves is found where it now is.
    rx.datagram(1.0, ip(23), &packet(2, 4, 1, 1).encode());
    assert_eq!(rx.sources_on(4, 1.0)[0].address, ip(23));
    // And one that turns out to be us is not "someone else".
    rx.own = Some(cid(2));
    assert_eq!(rx.sources_on(4, 1.0).len(), 1);
}

/// Universe discovery: pages of 512, ascending; a source announcing nothing
/// still says so; a receiver collects the list.
#[test]
fn universe_discovery() {
    let many: Vec<u16> = (1..=1000).rev().chain([5, 5]).collect();
    let pages = discovery::pages(cid(1), "Desk", &many);
    assert_eq!(pages.len(), 2);
    assert_eq!(
        (pages[0].page, pages[0].last_page, pages[1].page),
        (0, 1, 1)
    );
    assert_eq!(pages[0].universes.len(), 512);
    assert_eq!(pages[1].universes.len(), 488);
    assert_eq!(pages[0].universes[..3], [1, 2, 3], "sorted, deduplicated");

    let bytes = pages[1].encode();
    assert_eq!(bytes.len(), 120 + 2 * 488);
    // Eight bytes of layer header and 976 of universes: 984 = 0x3d8.
    assert_eq!(
        &bytes[112..114],
        &[0x73, 0xd8],
        "discovery layer flags|length"
    );
    assert_eq!(DiscoveryPacket::decode(&bytes).unwrap(), pages[1]);

    let empty = discovery::pages(cid(1), "Desk", &[]);
    assert_eq!(empty.len(), 1);
    assert!(empty[0].universes.is_empty());

    let mut rx = Receiver::default();
    for p in &pages {
        assert!(matches!(
            rx.datagram(0.0, ip(1), &p.encode()),
            Received::Discovery(_)
        ));
    }
    assert_eq!(rx.sources().next().unwrap().announced.len(), 1000);
    // A new first page replaces the list.
    rx.datagram(
        10.0,
        ip(1),
        &discovery::pages(cid(1), "Desk", &[7])[0].encode(),
    );
    assert_eq!(rx.sources().next().unwrap().announced.len(), 1);

    let mut unsorted = discovery::pages(cid(1), "Desk", &[1, 2])[0].encode();
    unsorted[120..124].copy_from_slice(&[0, 2, 0, 1]);
    assert!(DiscoveryPacket::decode(&unsorted).is_err());
}

/// Levels are start code zero. Text, test data and any other start code are
/// handed over as what they are, never as levels, and count in the stream's
/// one sequence.
#[test]
fn other_start_codes_are_not_levels() {
    let mut rx = Receiver::default();
    for code in [0x17_u8, 0x55, 0xCF, 0x91] {
        let mut p = packet(1, 1, code, 200);
        p.start_code = code;
        let got = rx.datagram(0.0, ip(1), &p.encode());
        assert_eq!(levels(&got), None, "start code {code:#x}: {got:?}");
        assert_eq!(
            got,
            Received::OtherData {
                cid: cid(1),
                universe: 1,
                start_code: code,
                data: vec![200; 512]
            }
        );
    }
}

/// E1.31 §6.7.2: a packet is out of sequence when it is behind by less than
/// twenty. Twenty behind is a source that restarted.
#[test]
fn twenty_behind_is_a_restart() {
    let mut rx = Receiver::default();
    rx.datagram(0.0, ip(1), &packet(1, 1, 100, 1).encode());
    assert_eq!(
        rx.datagram(0.0, ip(1), &packet(1, 1, 81, 2).encode()),
        Received::OutOfOrder
    );
    assert_eq!(
        levels(&rx.datagram(0.0, ip(1), &packet(1, 1, 80, 3).encode())),
        Some(3)
    );
}

/// What the standard has receivers discard: a post-amble, a DMP layer that
/// is not the one property range of DMX, and a sync packet for no universe.
#[test]
fn fields_the_standard_fixes_are_checked() {
    let good = packet(1, 1, 0, 5).encode();
    for (at, what) in [
        (3, "post-amble"),
        (117, "DMP vector"),
        (118, "address and data type"),
        (120, "first property address"),
        (122, "address increment"),
    ] {
        let mut rx = Receiver::default();
        let mut bad = good.clone();
        bad[at] ^= 0x04;
        assert!(
            matches!(rx.datagram(0.0, ip(1), &bad), Received::Malformed(_)),
            "{what}"
        );
    }
    let sync = SyncPacket {
        cid: cid(1),
        sequence: 0,
        sync_address: 0,
    };
    assert!(matches!(
        Receiver::default().datagram(0.0, ip(1), &sync.encode()),
        Received::Malformed(_)
    ));
}

/// A dropped packet names its stream, so a monitor counts it against the one
/// console it came from and not every one at that address.
#[test]
fn an_out_of_order_packet_names_its_stream() {
    let mut rx = Receiver::default();
    assert_eq!(rx.last_out_of_order(), None);
    // Two consoles on one machine, each with two universes.
    for from in [1, 2] {
        for universe in [1, 2] {
            rx.datagram(0.0, ip(1), &packet(from, universe, 10, 1).encode());
        }
    }
    assert_eq!(rx.last_out_of_order(), None);
    assert_eq!(
        rx.datagram(0.0, ip(1), &packet(2, 1, 9, 1).encode()),
        Received::OutOfOrder
    );
    assert_eq!(rx.last_out_of_order(), Some((cid(2), 1)));
}

/// Sources stay listed until they are forgotten; one that announces its
/// universes every ten seconds is not gone.
#[test]
fn silent_sources_can_be_forgotten() {
    let mut rx = Receiver::default();
    rx.datagram(0.0, ip(1), &packet(1, 1, 0, 1).encode());
    let announce = discovery::pages(cid(2), "Desk 2", &[4])[0].encode();
    for t in [0.0, 10.0, 20.0] {
        rx.datagram(t, ip(2), &announce);
    }
    assert!(rx.forget(20.0, SOURCE_GONE).is_empty());
    let gone = rx.forget(30.0, SOURCE_GONE);
    assert_eq!(gone.iter().map(|s| s.cid).collect::<Vec<_>>(), [cid(1)]);
    assert_eq!(rx.sources().map(|s| s.cid).collect::<Vec<_>>(), [cid(2)]);
    assert!(rx.expire(30.0).is_empty(), "nor is its stream lost later");
}
