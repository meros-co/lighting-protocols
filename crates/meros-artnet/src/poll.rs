// SPDX-License-Identifier: MIT
//! Discovery: `ArtPoll` and `ArtPollReply`, and the table a controller builds
//! from the replies.
//!
//! The parts the field gets wrong:
//!
//! * **Reply on poll and unsolicited on change**, from every address the node
//!   binds.
//! * **Multi-port nodes on one IP** (the Art-Net 4 change): each logical port
//!   is described by its own reply, told apart by `BindIndex` from 1.
//! * **Older nodes describe up to four ports in one reply**, `NumPorts` of
//!   them, sharing the reply's Net and Sub-Net. Every one is read.
//! * **Overlapping Port-Addresses** between nodes are listed and reported, not
//!   guessed at.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;

use crate::PacketError;
use crate::address::PortAddress;
use crate::wire::{byte, check, header, opcode, put_text, text};

/// `ArtPoll`.
pub const OP_POLL: u16 = 0x2000;
/// `ArtPollReply`.
pub const OP_POLL_REPLY: u16 = 0x2100;
/// The Art-Net UDP port, 6454.
pub const PORT: u16 = 0x1936;
/// An Art-Net 4 `ArtPollReply` is this long.
pub const POLL_REPLY_LEN: usize = 239;
/// The most ports one `ArtPollReply` describes.
pub const PORTS_PER_REPLY: usize = 4;

/// `ArtPollReply` style: a node.
pub const STYLE_NODE: u8 = 0x00;
/// `ArtPollReply` style: a lighting console.
pub const STYLE_CONTROLLER: u8 = 0x01;

/// `ArtPoll` flag: send `ArtPollReply` whenever the node's state changes.
pub const POLL_REPLY_ON_CHANGE: u8 = 0b0000_0010;

/// `ArtPoll`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtPoll {
    /// Flags.
    pub flags: u8,
    /// Lowest diagnostic priority wanted.
    pub diag_priority: u8,
    /// Only nodes with a port in this range should reply (Art-Net 4); `None`
    /// for all.
    pub targets: Option<(PortAddress, PortAddress)>,
}

impl ArtPoll {
    /// Encode.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = header(OP_POLL);
        b.push(
            self.flags
                | if self.targets.is_some() {
                    0b0010_0000
                } else {
                    0
                },
        );
        b.push(self.diag_priority);
        let (top, bottom) = self.targets.map_or((0, 0), |(lo, hi)| (hi.get(), lo.get()));
        b.extend_from_slice(&top.to_be_bytes());
        b.extend_from_slice(&bottom.to_be_bytes());
        b.extend_from_slice(&[0; 4]);
        b
    }

    /// Encode, saying who polls: the sender's ESTA manufacturer and OEM codes.
    #[must_use]
    pub fn encode_from(&self, esta: u16, oem: u16) -> Vec<u8> {
        let mut b = self.encode();
        b.truncate(18);
        b.extend_from_slice(&esta.to_be_bytes());
        b.extend_from_slice(&oem.to_be_bytes());
        b
    }

    /// Decode: the fourteen-byte form of older senders, or Art-Net 4's.
    ///
    /// # Errors
    /// [`PacketError`].
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        check(b, OP_POLL)?;
        let flags = byte(b, 12)?;
        let targets = if flags & 0b0010_0000 != 0 {
            let top = u16::from_be_bytes([byte(b, 14)?, byte(b, 15)?]);
            let bottom = u16::from_be_bytes([byte(b, 16)?, byte(b, 17)?]);
            Some((
                PortAddress::new(bottom).ok_or(PacketError::Invalid)?,
                PortAddress::new(top).ok_or(PacketError::Invalid)?,
            ))
        } else {
            None
        };
        Ok(Self {
            flags: flags & !0b0010_0000,
            diag_priority: byte(b, 13)?,
            targets,
        })
    }
}

/// One logical port of a node: which Port-Address, and which way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Port {
    /// Its Port-Address.
    pub address: PortAddress,
    /// Receives DMX from the network and outputs it.
    pub output: bool,
}

/// `ArtPollReply`: one per logical port from an Art-Net 4 node, up to four
/// ports in one from an older one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtPollReply {
    /// The node's address.
    pub ip: Ipv4Addr,
    /// Firmware version.
    pub version: u16,
    /// OEM code.
    pub oem: u16,
    /// ESTA manufacturer code.
    pub esta: u16,
    /// Short name, up to 17 characters.
    pub short_name: String,
    /// Long name, up to 63 characters.
    pub long_name: String,
    /// The node's status report.
    pub report: String,
    /// The ports this reply describes: one from an Art-Net 4 node, up to
    /// [`PORTS_PER_REPLY`] from an older one. A port that both inputs and
    /// outputs is listed once each way.
    pub ports: Vec<Port>,
    /// The node's MAC address.
    pub mac: [u8; 6],
    /// The root address of the node, for multi-port nodes behind one IP.
    pub bind_ip: Ipv4Addr,
    /// Which logical port, from 1.
    pub bind_index: u8,
}

impl ArtPollReply {
    /// Encode: 239 bytes, Art-Net 4. `ArtPollReply` carries no version.
    ///
    /// The first [`PORTS_PER_REPLY`] ports are described, with the first
    /// one's Net and Sub-Net: a reply has one of each, so the ports in it
    /// must share them.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        self.encode_as(STYLE_NODE)
    }

    /// Encode, saying what kind of device sends it: [`STYLE_NODE`] or
    /// [`STYLE_CONTROLLER`].
    #[must_use]
    pub fn encode_as(&self, style: u8) -> Vec<u8> {
        let ports = self.ports.get(..PORTS_PER_REPLY).unwrap_or(&self.ports);
        let first = ports.first().map(|p| p.address);
        let mut b = Vec::with_capacity(POLL_REPLY_LEN);
        b.extend_from_slice(&crate::ID);
        b.extend_from_slice(&OP_POLL_REPLY.to_le_bytes());
        b.extend_from_slice(&self.ip.octets());
        b.extend_from_slice(&PORT.to_le_bytes());
        b.extend_from_slice(&self.version.to_be_bytes());
        b.push(first.map_or(0, PortAddress::net));
        b.push(first.map_or(0, PortAddress::subnet));
        b.extend_from_slice(&self.oem.to_be_bytes());
        b.push(0); // UBEA
        b.push(0); // Status1
        b.extend_from_slice(&self.esta.to_le_bytes());
        put_text(&mut b, &self.short_name, 18);
        put_text(&mut b, &self.long_name, 64);
        put_text(&mut b, &self.report, 64);
        // NumPorts: at most four, so it fits.
        b.extend_from_slice(&u16::try_from(ports.len()).unwrap_or(0).to_be_bytes());
        // Per port: its type (DMX512, and which way), GoodInput, GoodOutputA,
        // SwIn and SwOut.
        let field = |f: &dyn Fn(&Port) -> u8| -> [u8; PORTS_PER_REPLY] {
            let mut out = [0; PORTS_PER_REPLY];
            for (slot, p) in out.iter_mut().zip(ports) {
                *slot = f(p);
            }
            out
        };
        b.extend_from_slice(&field(&|p| if p.output { 0x80 } else { 0x40 }));
        b.extend_from_slice(&[0; PORTS_PER_REPLY]); // GoodInput
        b.extend_from_slice(&field(&|p| if p.output { 0x80 } else { 0 }));
        b.extend_from_slice(&field(&|p| {
            if p.output { 0 } else { p.address.universe() }
        }));
        b.extend_from_slice(&field(&|p| {
            if p.output { p.address.universe() } else { 0 }
        }));
        b.extend_from_slice(&[0, 0, 0]); // AcnPriority, SwMacro, SwRemote
        b.extend_from_slice(&[0, 0, 0]); // Spare
        b.push(style);
        b.extend_from_slice(&self.mac);
        b.extend_from_slice(&self.bind_ip.octets());
        b.push(self.bind_index);
        b.push(0b0000_1000); // Status2: 15-bit Port-Addresses
        b.resize(POLL_REPLY_LEN, 0);
        b
    }

    /// Decode. Replies shorter than Art-Net 4's are accepted as far as they
    /// go: older nodes are common, and they are still nodes.
    ///
    /// # Errors
    /// [`PacketError`].
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        let op = opcode(b)?;
        if op != OP_POLL_REPLY {
            return Err(PacketError::OtherOpcode(op));
        }
        if b.len() < 207 {
            return Err(PacketError::Invalid);
        }
        let ip = |at| -> Result<Ipv4Addr, PacketError> {
            Ok(Ipv4Addr::new(
                byte(b, at)?,
                byte(b, at + 1)?,
                byte(b, at + 2)?,
                byte(b, at + 3)?,
            ))
        };
        let (net, subnet) = (byte(b, 18)? & 0x7F, byte(b, 19)? & 0xF);
        // NumPorts is the larger of the inputs and outputs; a node that sets
        // none is read by its port types alone.
        let count = match usize::from(u16::from_be_bytes([byte(b, 172)?, byte(b, 173)?])) {
            0 => PORTS_PER_REPLY,
            n => n.min(PORTS_PER_REPLY),
        };
        let mut ports = Vec::new();
        for i in 0..count {
            let kind = byte(b, 174 + i)?;
            for (output, switch) in [(true, 190), (false, 186)] {
                if kind & if output { 0x80 } else { 0x40 } != 0 {
                    let universe = byte(b, switch + i)? & 0xF;
                    let address = PortAddress::from_parts(net, subnet, universe)
                        .ok_or(PacketError::Invalid)?;
                    ports.push(Port { address, output });
                }
            }
        }
        let mut mac = [0; 6];
        if let Some(m) = b.get(201..207) {
            mac.copy_from_slice(m);
        }
        let node_ip = ip(10)?;
        Ok(Self {
            ip: node_ip,
            version: u16::from_be_bytes([byte(b, 16)?, byte(b, 17)?]),
            oem: u16::from_be_bytes([byte(b, 20)?, byte(b, 21)?]),
            esta: u16::from_le_bytes([byte(b, 24)?, byte(b, 25)?]),
            short_name: text(b, 26, 18),
            long_name: text(b, 44, 64),
            report: text(b, 108, 64),
            ports,
            mac,
            bind_ip: if b.len() >= 211 { ip(207)? } else { node_ip },
            bind_index: if b.len() > 211 { byte(b, 211)? } else { 0 },
        })
    }
}

/// A node as it describes itself: everything its replies share, and its
/// ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Address.
    pub ip: Ipv4Addr,
    /// MAC.
    pub mac: [u8; 6],
    /// Short name.
    pub short_name: String,
    /// Long name.
    pub long_name: String,
    /// Status report.
    pub report: String,
    /// Firmware version.
    pub version: u16,
    /// ESTA manufacturer code.
    pub esta: u16,
    /// OEM code.
    pub oem: u16,
    /// Its logical ports.
    pub ports: Vec<Port>,
}

impl Node {
    /// The replies this node sends to a poll, or unsolicited on a change:
    /// one per logical port, `BindIndex` from 1, all bound to its own IP.
    #[must_use]
    pub fn poll_replies(&self) -> Vec<ArtPollReply> {
        self.ports
            .iter()
            .zip(1..=u8::MAX)
            .map(|(port, bind_index)| ArtPollReply {
                ip: self.ip,
                version: self.version,
                oem: self.oem,
                esta: self.esta,
                short_name: self.short_name.clone(),
                long_name: self.long_name.clone(),
                report: self.report.clone(),
                ports: vec![*port],
                mac: self.mac,
                bind_ip: self.ip,
                bind_index,
            })
            .collect()
    }

    /// Whether the node should answer a poll limited to a Port-Address
    /// range.
    #[must_use]
    pub fn answers(&self, poll: &ArtPoll) -> bool {
        poll.targets
            .is_none_or(|(lo, hi)| self.ports.iter().any(|p| (lo..=hi).contains(&p.address)))
    }
}

/// What a controller learns from the replies: every node's ports, and every
/// Port-Address two nodes both output.
///
/// A node is known by its `BindIp`, or by its own address when it gives none,
/// as older nodes do.
#[derive(Clone, Debug, Default)]
pub struct NodeTable {
    ports: BTreeMap<(Ipv4Addr, u8), ArtPollReply>,
}

impl NodeTable {
    /// Take in a reply. A later reply for the same bound port replaces it.
    pub fn heard(&mut self, reply: ArtPollReply) {
        let node = if reply.bind_ip.is_unspecified() {
            reply.ip
        } else {
            reply.bind_ip
        };
        // An index of 0 is what a node without the field says of its one port.
        self.ports.insert((node, reply.bind_index.max(1)), reply);
    }

    /// Every port heard, by bound address and index.
    pub fn ports(&self) -> impl Iterator<Item = &ArtPollReply> {
        self.ports.values()
    }

    /// Output Port-Addresses claimed by more than one node, with the nodes.
    /// Both are listed; which is meant is the operator's to say.
    #[must_use]
    pub fn conflicts(&self) -> BTreeMap<PortAddress, BTreeSet<Ipv4Addr>> {
        let mut by_address: BTreeMap<PortAddress, BTreeSet<Ipv4Addr>> = BTreeMap::new();
        for ((node, _), r) in &self.ports {
            for p in r.ports.iter().filter(|p| p.output) {
                by_address.entry(p.address).or_default().insert(*node);
            }
        }
        by_address.retain(|_, nodes| nodes.len() > 1);
        by_address
    }
}
