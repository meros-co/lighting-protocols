// SPDX-License-Identifier: MIT
//! Art-Net 4: Port-Addresses, `ArtDmx`/`ArtNzs`/`ArtSync`, the rate rule,
//! `ArtPoll`/`ArtPollReply` with multi-port nodes, overlapping addresses,
//! RDM over Art-Net and `ArtTrigger`.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::net::Ipv4Addr;

use meros_artnet::dmx::{self, ArtDmx, DmxPacer};
use meros_artnet::poll::{ArtPoll, ArtPollReply, Node, NodeTable, Port};
use meros_artnet::rdm::{
    ArtRdm, ArtTodControl, ArtTodData, ArtTodRequest, TodAssembler, TodCommand, TodResponse, Uid,
};
use meros_artnet::trigger::{ArtTrigger, OEM_GENERAL, TriggerKey};
use meros_artnet::{Packet, PacketError, PortAddress, classify};

fn pa(net: u8, sub: u8, uni: u8) -> PortAddress {
    PortAddress::from_parts(net, sub, uni).unwrap()
}

/// Both forms of the address, because paperwork uses both.
#[test]
fn port_addresses() {
    let a = pa(1, 2, 3);
    assert_eq!(a.get(), 291);
    assert_eq!(
        (a.net(), a.subnet(), a.universe(), a.sub_uni()),
        (1, 2, 3, 0x23)
    );
    assert_eq!(a.to_string(), "1:2:3 (291)");
    assert_eq!(PortAddress::new(291), Some(a));
    assert_eq!(PortAddress::new(0x7FFF).unwrap().net(), 127);
    assert_eq!(PortAddress::new(0x8000), None);
    assert_eq!(PortAddress::from_parts(128, 0, 0), None);
    assert_eq!(PortAddress::from_parts(0, 16, 0), None);
    assert_eq!(PortAddress::from_parts(0, 0, 16), None);
}

/// `ArtDmx` at the specification's offsets; lengths even from 2 to 512;
/// `ArtNzs` for other start codes; `ArtSync`.
#[test]
fn dmx_packets() {
    let p = ArtDmx {
        sequence: 7,
        physical: 2,
        port: pa(1, 2, 3),
        start_code: 0,
        slots: (0..=255).chain(0..=255).collect(),
    };
    let b = p.encode();
    assert_eq!(b.len(), 18 + 512);
    assert_eq!(&b[..8], b"Art-Net\0");
    assert_eq!((b[8], b[9]), (0x00, 0x50), "opcode, low byte first");
    assert_eq!((b[10], b[11]), (0, 14), "version, high byte first");
    assert_eq!(
        (b[12], b[13], b[14], b[15]),
        (7, 2, 0x23, 1),
        "sequence, physical, SubUni, Net"
    );
    assert_eq!((b[16], b[17]), (0x02, 0x00), "length, high byte first");
    assert_eq!(ArtDmx::decode(&b).unwrap(), p);

    let odd = ArtDmx {
        slots: vec![9; 3],
        ..p.clone()
    };
    assert_eq!(
        ArtDmx::decode(&odd.encode()).unwrap().slots,
        vec![9, 9, 9, 0],
        "even"
    );
    let one = ArtDmx {
        slots: vec![5],
        ..p.clone()
    };
    assert_eq!(
        ArtDmx::decode(&one.encode()).unwrap().slots,
        vec![5, 0],
        "at least 2"
    );
    let big = ArtDmx {
        slots: vec![1; 600],
        ..p.clone()
    };
    assert_eq!(big.encode().len(), 18 + 512);

    let nzs = ArtDmx {
        start_code: 0x17,
        slots: vec![b'h', b'i', b'!'],
        physical: 0,
        ..p.clone()
    };
    let b = nzs.encode();
    assert_eq!(
        (b[9], b[13], b[17]),
        (0x51, 0x17, 3),
        "ArtNzs, start code, odd length allowed"
    );
    assert_eq!(ArtDmx::decode(&b).unwrap(), nzs);
    let empty = ArtDmx {
        slots: Vec::new(),
        ..nzs.clone()
    };
    assert_eq!(
        ArtDmx::decode(&empty.encode()).unwrap().slots,
        vec![0],
        "at least 1"
    );
    // A Net byte with its unused top bit set is still that Net.
    let mut high = p.encode();
    high[15] |= 0x80;
    assert_eq!(ArtDmx::decode(&high).unwrap().port, pa(1, 2, 3));

    let mut bad = p.encode();
    bad[17] = 3; // odd ArtDmx length
    bad[16] = 0;
    assert_eq!(ArtDmx::decode(&bad).unwrap().slots, p.slots[..3]);
    let mut short = p.encode();
    short.truncate(100);
    assert_eq!(ArtDmx::decode(&short), Err(PacketError::Invalid));
    let mut old = p.encode();
    old[11] = 13;
    assert_eq!(ArtDmx::decode(&old), Err(PacketError::OldVersion(13)));

    let sync = dmx::art_sync();
    assert_eq!(sync.len(), 14);
    assert!(dmx::is_sync(&sync));
    assert!(!dmx::is_sync(&p.encode()));
    assert!(!dmx::is_sync(&sync[..12]), "cut short");
    assert_eq!(classify(&sync), Ok(Packet::Sync));
}

/// Changed data goes at once; unchanged no faster than 44 Hz, and at least
/// every keep-alive.
#[test]
fn the_rate_rule() {
    let mut pacer = DmxPacer::default();
    let a = [1_u8; 8];
    let b = [2_u8; 8];
    assert!(pacer.should_send(0.0, &a));
    assert!(!pacer.should_send(0.1, &a));
    assert!(pacer.should_send(0.11, &b), "a change goes at once");
    assert!(!pacer.should_send(1.0, &b));
    assert!(pacer.should_send(1.12, &b), "keep-alive");
    let mut eager = DmxPacer::with_keepalive(0.001);
    assert!(eager.should_send(0.0, &a));
    assert!(!eager.should_send(0.01, &a), "never above 44 Hz unchanged");
    assert!(eager.should_send(0.03, &a));
}

fn node(ports: &[Port]) -> Node {
    Node {
        ip: Ipv4Addr::new(2, 0, 0, 10),
        mac: [1, 2, 3, 4, 5, 6],
        short_name: "Gateway".into(),
        long_name: "Four-port gateway".into(),
        report: "#0001 [0000] ok".into(),
        version: 0x0102,
        esta: 0x7FF0,
        oem: 0x1234,
        ports: ports.to_vec(),
    }
}

/// Polls in both forms; replies at the Art-Net 4 offsets, one per logical
/// port with `BindIndex` from 1.
#[test]
fn poll_and_reply() {
    let all = ArtPoll {
        flags: 0b10,
        diag_priority: 0x10,
        targets: None,
    };
    assert_eq!(ArtPoll::decode(&all.encode()).unwrap(), all);
    let targeted = ArtPoll {
        targets: Some((pa(0, 0, 0), pa(0, 0, 3))),
        ..all
    };
    let b = targeted.encode();
    assert_eq!(b.len(), 22);
    assert_eq!(ArtPoll::decode(&b).unwrap(), targeted);
    assert_eq!(
        ArtPoll::decode(&all.encode()[..14]).unwrap(),
        all,
        "an older, 14-byte poll"
    );
    assert_eq!(
        ArtPoll::decode(&b[..14]),
        Err(PacketError::Invalid),
        "targeted, but cut short"
    );

    let ports = [
        Port {
            address: pa(0, 1, 0),
            output: true,
        },
        Port {
            address: pa(0, 1, 1),
            output: true,
        },
        Port {
            address: pa(0, 1, 2),
            output: false,
        },
    ];
    let n = node(&ports);
    let replies = n.poll_replies();
    assert_eq!(
        replies.iter().map(|r| r.bind_index).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    let b = replies[1].encode();
    assert_eq!(b.len(), 239);
    assert_eq!((b[8], b[9]), (0x00, 0x21));
    assert_eq!(&b[10..14], &[2, 0, 0, 10], "IP");
    assert_eq!((b[14], b[15]), (0x36, 0x19), "port 6454, low byte first");
    assert_eq!((b[16], b[17]), (1, 2), "version");
    assert_eq!((b[18], b[19]), (0, 1), "net and sub-net switches");
    assert_eq!((b[20], b[21]), (0x12, 0x34), "OEM, high byte first");
    assert_eq!((b[24], b[25]), (0xF0, 0x7F), "ESTA, low byte first");
    assert_eq!(&b[26..33], b"Gateway");
    assert_eq!((b[172], b[173], b[174]), (0, 1, 0x80), "one port, output");
    assert_eq!(b[190], 1, "SwOut: universe 1");
    assert_eq!(&b[201..207], &[1, 2, 3, 4, 5, 6], "MAC");
    assert_eq!(&b[207..211], &[2, 0, 0, 10], "BindIp");
    assert_eq!(b[211], 2, "BindIndex");
    assert_eq!(ArtPollReply::decode(&b).unwrap(), replies[1]);
    let input = ArtPollReply::decode(&replies[2].encode()).unwrap();
    assert_eq!(
        input.ports,
        [Port {
            address: pa(0, 1, 2),
            output: false
        }]
    );
    // An older, shorter reply is still a node.
    let old = ArtPollReply::decode(&b[..207]).unwrap();
    assert_eq!(
        (old.bind_ip, old.bind_index),
        (Ipv4Addr::new(2, 0, 0, 10), 0)
    );
    assert_eq!(ArtPollReply::decode(&b[..100]), Err(PacketError::Invalid));
    assert_eq!(
        ArtPollReply::decode(&b[..195]),
        Err(PacketError::Invalid),
        "shorter than any version"
    );
    // Names fill their field with room for the terminator.
    let long = ArtPollReply {
        short_name: "A very long short name".into(),
        ..replies[0].clone()
    };
    assert_eq!(
        ArtPollReply::decode(&long.encode()).unwrap().short_name,
        "A very long short"
    );

    assert!(n.answers(&all));
    assert!(!n.answers(&targeted), "ports 0:1:x are not in 0:0:0–3");
    let ours = ArtPoll {
        targets: Some((pa(0, 1, 2), pa(0, 1, 9))),
        ..all
    };
    assert!(n.answers(&ours));
    let elsewhere = ArtPoll {
        targets: Some((pa(1, 0, 0), pa(1, 0, 3))),
        ..all
    };
    assert!(!n.answers(&elsewhere));
}

/// Two nodes claiming one output Port-Address: both listed, the conflict
/// reported, no guess.
#[test]
fn overlapping_port_addresses_are_reported() {
    let out = |a| Port {
        address: a,
        output: true,
    };
    let mut table = NodeTable::default();
    let mut a = node(&[out(pa(0, 0, 1)), out(pa(0, 0, 2))]);
    let mut b = node(&[
        out(pa(0, 0, 2)),
        Port {
            address: pa(0, 0, 1),
            output: false,
        },
    ]);
    b.ip = Ipv4Addr::new(2, 0, 0, 11);
    for r in a.poll_replies().into_iter().chain(b.poll_replies()) {
        table.heard(r);
    }
    assert_eq!(table.ports().count(), 4);
    let conflicts = table.conflicts();
    assert_eq!(
        conflicts.len(),
        1,
        "an input on the same address is not a conflict"
    );
    assert_eq!(
        conflicts[&pa(0, 0, 2)].iter().copied().collect::<Vec<_>>(),
        vec![Ipv4Addr::new(2, 0, 0, 10), Ipv4Addr::new(2, 0, 0, 11)]
    );
    // A node repatching replaces its own entry.
    a.ports = vec![out(pa(0, 0, 1)), out(pa(0, 0, 3))];
    for r in a.poll_replies() {
        table.heard(r);
    }
    assert!(table.conflicts().is_empty());
}

/// `ArtTrigger`, and classification of everything.
#[test]
fn triggers_and_classification() {
    let t = ArtTrigger {
        oem: OEM_GENERAL,
        key: 1,
        sub_key: 12,
        data: vec![7; 3],
    };
    let b = t.encode();
    assert_eq!(b.len(), 530);
    assert_eq!(
        (b[9], b[14], b[15], b[16], b[17]),
        (0x99, 0xFF, 0xFF, 1, 12)
    );
    let back = ArtTrigger::decode(&b).unwrap();
    assert_eq!(
        (back.meaning(), back.sub_key, &back.data[..3]),
        (TriggerKey::Macro, 12, &[7, 7, 7][..])
    );
    for (key, meaning) in [
        (0, TriggerKey::Ascii),
        (2, TriggerKey::Soft),
        (3, TriggerKey::Show),
        (9, TriggerKey::Other(9)),
    ] {
        assert_eq!(ArtTrigger { key, ..t.clone() }.meaning(), meaning);
    }
    for key in [1, 3] {
        assert_eq!(
            ArtTrigger {
                oem: 0x1234,
                key,
                ..t.clone()
            }
            .meaning(),
            TriggerKey::Other(key),
            "one manufacturer's keys mean what it says"
        );
    }

    assert!(matches!(classify(&b), Ok(Packet::Trigger(_))));
    let d = ArtDmx {
        sequence: 0,
        physical: 0,
        port: pa(0, 0, 0),
        start_code: 0,
        slots: vec![0; 2],
    };
    assert!(matches!(classify(&d.encode()), Ok(Packet::Dmx(_))));
    let poll = ArtPoll {
        flags: 0,
        diag_priority: 0,
        targets: None,
    };
    assert!(matches!(classify(&poll.encode()), Ok(Packet::Poll(_))));
    let reply = node(&[]).poll_replies();
    assert!(reply.is_empty(), "a node with no ports says nothing");
    let reply = node(&[Port {
        address: pa(0, 0, 0),
        output: true,
    }])
    .poll_replies();
    assert!(matches!(
        classify(&reply[0].encode()),
        Ok(Packet::PollReply(_))
    ));
    let mut other = poll.encode();
    other[9] = 0x42;
    assert_eq!(classify(&other), Ok(Packet::Other(0x4200)));
    assert_eq!(classify(b"sACN? no"), Err(PacketError::NotArtNet));
}

/// An older node describes up to four ports in one reply. Every one is read,
/// a port that goes both ways counts each way, and the node table finds
/// conflicts among them.
#[test]
fn an_older_reply_describes_every_port() {
    let one = node(&[Port {
        address: pa(0, 0, 0),
        output: true,
    }])
    .poll_replies()[0]
        .clone();
    let four = ArtPollReply {
        ports: [0, 1, 2, 3]
            .into_iter()
            .map(|u| Port {
                address: pa(3, 4, u),
                output: u != 2,
            })
            .collect(),
        ..one
    };
    let b = four.encode();
    assert_eq!((b[18], b[19]), (3, 4), "the shared Net and Sub-Net");
    assert_eq!((b[172], b[173]), (0, 4), "NumPorts");
    assert_eq!(&b[174..178], &[0x80, 0x80, 0x40, 0x80], "PortTypes");
    assert_eq!(&b[186..190], &[0, 0, 2, 0], "SwIn");
    assert_eq!(&b[190..194], &[0, 1, 0, 3], "SwOut");
    assert_eq!(ArtPollReply::decode(&b).unwrap(), four);

    // A port that inputs and outputs, from a node that leaves NumPorts at 0.
    let mut both = b.clone();
    both[173] = 0;
    both[174..178].copy_from_slice(&[0xC0, 0, 0, 0]);
    both[186] = 5;
    both[190] = 6;
    let ports = ArtPollReply::decode(&both).unwrap().ports;
    assert_eq!(
        ports,
        [
            Port {
                address: pa(3, 4, 6),
                output: true
            },
            Port {
                address: pa(3, 4, 5),
                output: false
            },
        ]
    );
    // Ports past NumPorts are not read, whatever their bytes say.
    let mut one = b.clone();
    one[173] = 1;
    assert_eq!(ArtPollReply::decode(&one).unwrap().ports.len(), 1);

    // Two older nodes each driving 3:4:3: a conflict, as with Art-Net 4.
    let mut table = NodeTable::default();
    table.heard(four.clone());
    table.heard(ArtPollReply {
        ip: Ipv4Addr::new(2, 0, 0, 20),
        bind_ip: Ipv4Addr::new(2, 0, 0, 20),
        ports: vec![Port {
            address: pa(3, 4, 3),
            output: true,
        }],
        ..four
    });
    assert_eq!(
        table.conflicts().keys().copied().collect::<Vec<_>>(),
        [pa(3, 4, 3)]
    );
}

fn uid(n: u32) -> Uid {
    let d = n.to_be_bytes();
    [0x7F, 0xF0, d[0], d[1], d[2], d[3]]
}

/// RDM over Art-Net: a controller asks for the devices behind its ports, a
/// node answers with its table in as many blocks as it takes, the controller
/// puts it back together, flushes it, and sends RDM messages through.
#[test]
fn rdm_over_art_net() {
    // The request: the Net once, then the low byte of each address.
    let ports = [pa(1, 2, 3), pa(1, 2, 4)];
    let req = ArtTodRequest::for_ports(&ports).unwrap();
    let b = req.encode();
    assert_eq!((b[8], b[9]), (0x00, 0x80));
    assert_eq!((b[10], b[11]), (0, 14));
    assert_eq!((b[21], b[22], b[23]), (1, 0x00, 2), "Net, TodFull, count");
    assert_eq!(&b[24..26], &[0x23, 0x24]);
    assert_eq!(b.len(), 56, "room for 32 addresses, always");
    assert!(b[26..].iter().all(|x| *x == 0));
    assert_eq!(ArtTodRequest::decode(&b).unwrap(), req);
    assert_eq!(req.ports().unwrap(), ports);
    assert_eq!(
        ArtTodRequest::for_ports(&[pa(1, 0, 0), pa(2, 0, 0)]),
        None,
        "one Net per request"
    );
    assert_eq!(ArtTodRequest::for_ports(&[pa(0, 0, 0); 33]), None);
    let mut short = b.clone();
    short.truncate(25);
    assert_eq!(ArtTodRequest::decode(&short), Err(PacketError::Invalid));

    // The answer: 250 devices, so two blocks of 200 and 50.
    let table: Vec<Uid> = (0..250).map(uid).collect();
    let blocks = ArtTodData::blocks(2, 3, pa(1, 2, 3), &table);
    assert_eq!(blocks.len(), 2);
    assert_eq!((blocks[0].uids.len(), blocks[1].uids.len()), (200, 50));
    let b = blocks[1].encode();
    assert_eq!((b[8], b[9]), (0x00, 0x81));
    assert_eq!((b[12], b[13]), (0x01, 2), "RDM version, physical port");
    assert_eq!(
        (b[20], b[21], b[22], b[23]),
        (3, 1, 0x00, 0x23),
        "BindIndex, Net, TodFull, address"
    );
    assert_eq!((b[24], b[25], b[26], b[27]), (0, 250, 1, 50));
    assert_eq!(&b[28..34], &uid(200));
    assert_eq!(b.len(), 28 + 50 * 6);
    assert_eq!(ArtTodData::decode(&b).unwrap(), blocks[1]);

    // Put back together, in whatever order the blocks arrive; a repeated
    // block counts once.
    let node = Ipv4Addr::new(2, 0, 0, 10);
    let mut asm = TodAssembler::default();
    assert_eq!(asm.heard(node, &blocks[1]), None);
    assert_eq!(asm.heard(node, &blocks[1]), None);
    assert_eq!(asm.heard(node, &blocks[0]), Some(table.clone()));
    // A table that changes size midway starts again.
    let smaller = ArtTodData::blocks(2, 3, pa(1, 2, 3), &table[..240]);
    assert_eq!(asm.heard(node, &blocks[0]), None);
    assert_eq!(asm.heard(node, &smaller[1]), None);
    assert_eq!(asm.heard(node, &smaller[0]), Some(table[..240].to_vec()));
    // An empty table is an answer; a refusal is not.
    let empty = ArtTodData::blocks(1, 1, pa(0, 0, 0), &[]);
    assert_eq!(asm.heard(node, &empty[0]), Some(Vec::new()));
    let nak = ArtTodData {
        response: TodResponse::Nak,
        ..empty[0].clone()
    };
    let back = ArtTodData::decode(&nak.encode()).unwrap();
    assert_eq!(back.response, TodResponse::Nak);
    assert_eq!(asm.heard(node, &back), None);

    // Control: flush a port's table.
    let flush = ArtTodControl {
        address: pa(1, 2, 3),
        command: TodCommand::Flush,
    };
    let b = flush.encode();
    assert_eq!(b.len(), ArtTodControl::LEN);
    assert_eq!((b[9], b[21], b[22], b[23]), (0x82, 1, 0x01, 0x23));
    assert_eq!(ArtTodControl::decode(&b).unwrap(), flush);
    let mut bad = b.clone();
    bad[22] = 9;
    assert_eq!(ArtTodControl::decode(&bad), Err(PacketError::Invalid));

    // An RDM message, without its start code.
    let message = vec![0x01, 0x18, 0x7F, 0xF0, 0, 0, 0, 1];
    let rdm = ArtRdm {
        address: pa(1, 2, 3),
        message: message.clone(),
    };
    let b = rdm.encode();
    assert_eq!(
        (b[9], b[12], b[21], b[22], b[23]),
        (0x83, 0x01, 1, 0x00, 0x23)
    );
    assert_eq!(&b[24..], &message[..]);
    assert_eq!(ArtRdm::decode(&b).unwrap(), rdm);
    let mut wrong = b.clone();
    wrong[12] = 2;
    assert_eq!(
        ArtRdm::decode(&wrong),
        Err(PacketError::Invalid),
        "not E1.20"
    );
    assert_eq!(
        ArtRdm::decode(&b[..24]),
        Err(PacketError::Invalid),
        "no message"
    );

    // And each is classified.
    assert!(matches!(classify(&req.encode()), Ok(Packet::TodRequest(_))));
    assert!(matches!(
        classify(&blocks[0].encode()),
        Ok(Packet::TodData(_))
    ));
    assert!(matches!(
        classify(&flush.encode()),
        Ok(Packet::TodControl(_))
    ));
    assert!(matches!(classify(&rdm.encode()), Ok(Packet::Rdm(_))));
}

/// Older nodes leave `BindIp` at zero. Each is still a node of its own, by
/// its address, so two that drive one Port-Address are a conflict.
#[test]
fn nodes_with_no_bind_ip_stay_apart() {
    let port = [Port {
        address: pa(0, 0, 1),
        output: true,
    }];
    let older = |last: u8| ArtPollReply {
        ip: Ipv4Addr::new(10, 0, 0, last),
        bind_ip: Ipv4Addr::UNSPECIFIED,
        bind_index: 0,
        ..node(&port).poll_replies()[0].clone()
    };
    let mut table = NodeTable::default();
    table.heard(older(1));
    table.heard(older(2));
    table.heard(older(1));
    assert_eq!(table.ports().count(), 2);
    let conflicts = table.conflicts();
    assert_eq!(
        conflicts[&pa(0, 0, 1)].iter().copied().collect::<Vec<_>>(),
        [Ipv4Addr::new(10, 0, 0, 1), Ipv4Addr::new(10, 0, 0, 2)]
    );
    // The same port, once with BindIndex 0 and once with 1, is one port.
    let mut one = NodeTable::default();
    one.heard(older(1));
    one.heard(ArtPollReply {
        bind_index: 1,
        ..older(1)
    });
    assert_eq!(one.ports().count(), 1);
}

/// Nodes that pad their names with spaces are named without them.
#[test]
fn padded_names_are_trimmed() {
    let reply = ArtPollReply {
        short_name: "Gateway   ".into(),
        long_name: "Four ports, stage left        ".into(),
        ..node(&[Port {
            address: pa(0, 0, 0),
            output: true,
        }])
        .poll_replies()[0]
            .clone()
    };
    let back = ArtPollReply::decode(&reply.encode()).unwrap();
    assert_eq!(back.short_name, "Gateway");
    assert_eq!(back.long_name, "Four ports, stage left");
}

/// A gateway built to the RDM draft marks its packets version 0 and is
/// otherwise the same.
#[test]
fn rdm_from_a_draft_gateway_is_read() {
    let rdm = ArtRdm {
        address: pa(0, 0, 1),
        message: vec![0x01, 0x18, 0x7F],
    };
    let mut b = rdm.encode();
    b[12] = 0;
    assert_eq!(ArtRdm::decode(&b), Ok(rdm));
}

/// A poll can say who polls, in the last four of its bytes.
#[test]
fn a_poll_says_who_asks() {
    let poll = ArtPoll {
        flags: 0b10,
        diag_priority: 0,
        targets: Some((pa(0, 0, 0), pa(0, 0, 3))),
    };
    let b = poll.encode_from(0x7FF0, 0x1234);
    assert_eq!(b.len(), 22);
    assert_eq!(b[..18], poll.encode()[..18]);
    assert_eq!(b[18..], [0x7F, 0xF0, 0x12, 0x34]);
    assert_eq!(ArtPoll::decode(&b), Ok(poll));
}

/// A whole RDM request and answer through a gateway, as a controller on the
/// network makes it: `ArtRdm` leaves the start code off, and it goes back on
/// before the message is read.
#[test]
fn an_rdm_request_through_a_gateway() {
    use meros_rdm::{CommandClass, Packet as Rdm, RdmUid, ResponseType, packet, pid};
    let (us, device) = (RdmUid::new(0x7FF0, 1), RdmUid::new(0x4150, 7));
    let over = |p: &Rdm| {
        ArtRdm {
            address: pa(0, 1, 5),
            message: p.encode()[1..].to_vec(),
        }
        .encode()
    };
    let read = |b: &[u8]| {
        let Ok(Packet::Rdm(r)) = classify(b) else {
            return None;
        };
        let mut message = vec![packet::START_CODE];
        message.extend(r.message);
        Some((r.address, Rdm::decode(&message).ok()?))
    };
    let mut ask = Rdm::request(CommandClass::Get, device, pid::DEVICE_LABEL, vec![]);
    ask.source = us;
    ask.transaction = 9;
    assert_eq!(read(&over(&ask)), Some((pa(0, 1, 5), ask.clone())));
    // The longest answer there is fits.
    let answer = ask.reply(device, ResponseType::Ack, vec![b'x'; packet::MAX_PDL]);
    assert_eq!(read(&over(&answer)), Some((pa(0, 1, 5), answer)));
}

/// An `ArtTodRequest` that ends at its last address asks the same thing.
#[test]
fn a_request_without_its_padding_is_read() {
    let ports = [pa(1, 2, 3), pa(1, 2, 4)];
    let req = ArtTodRequest::for_ports(&ports).unwrap();
    let whole = req.encode();
    for len in [26, 30, 56] {
        assert_eq!(ArtTodRequest::decode(&whole[..len]).as_ref(), Ok(&req));
    }
}

/// Lengths a receiver cannot use are still refused.
#[test]
fn dmx_lengths_out_of_range_are_refused() {
    let mut b = ArtDmx {
        sequence: 1,
        physical: 0,
        port: pa(0, 0, 0),
        start_code: 0,
        slots: vec![7; 512],
    }
    .encode();
    b.extend([0; 8]);
    for (len, slots) in [(0_u16, None), (1, Some(1)), (511, Some(511)), (513, None)] {
        b[16..18].copy_from_slice(&len.to_be_bytes());
        let got = ArtDmx::decode(&b).ok().map(|p| p.slots.len());
        assert_eq!(got, slots, "{len}");
    }
}
