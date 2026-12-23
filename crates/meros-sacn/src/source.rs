// SPDX-License-Identifier: MIT
//! Transmitting sACN.
//!
//! A [`Source`] owns a socket and the per-universe sequence counters, and knows
//! how to address a universe by multicast or unicast.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

use crate::error::{Result, SacnError};
use crate::packet::{Cid, DEFAULT_PRIORITY, DataPacket, MAX_PRIORITY, SyncPacket};
use crate::{PORT, is_valid_universe};

/// The multicast group for a universe: `239.255.<hi>.<lo>`.
///
/// The high byte of the universe number, then the low byte. Getting the byte
/// order backwards produces a system that works perfectly on universes 1–255 and
/// fails on everything above — which is a bug that ships, because most benches
/// never test universe 256.
#[must_use]
pub fn multicast_address(universe: u16) -> Ipv4Addr {
    let [hi, lo] = universe.to_be_bytes();
    Ipv4Addr::new(239, 255, hi, lo)
}

/// Where a universe's packets are sent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Destination {
    /// The universe's multicast group. The default, and what most rigs expect.
    #[default]
    Multicast,
    /// An explicit list, for rigs where multicast is unwelcome — a venue whose
    /// switches flood it, or a network shared with something that dislikes it.
    Unicast(Vec<IpAddr>),
}

/// An sACN transmitter.
///
/// Owns one socket and the sequence counter for each universe it sends. The
/// counters are **per universe**, which the standard requires and which a shared
/// counter would break the moment two universes are sent at different rates.
#[derive(Debug)]
pub struct Source {
    socket: UdpSocket,
    cid: Cid,
    name: String,
    priority: u8,
    preview: bool,
    sequence: BTreeMap<u16, u8>,
    sync_sequence: u8,
    destinations: BTreeMap<u16, Destination>,
    port: u16,
}

impl Source {
    /// Bind a source to an interface.
    ///
    /// `interface` is the local address to send from — the choice matters on a
    /// console with several NICs, where sending multicast out of the wrong one
    /// is the most common "the rig is dark" cause on a show day.
    ///
    /// **Interface selection is by bind address**, which is all `std` offers:
    /// the routing table then picks the outgoing interface. That is correct on
    /// every platform tested but is weaker than `IP_MULTICAST_IF`, which would
    /// pin it explicitly. If a multi-homed console is ever seen sending out the
    /// wrong NIC despite a correct bind, that is the thing to reach for, and it
    /// costs a `socket2` dependency.
    ///
    /// # Errors
    ///
    /// [`SacnError::Io`] if the socket cannot be bound or configured.
    pub fn bind(interface: Ipv4Addr, cid: Cid, name: &str) -> Result<Self> {
        let socket = UdpSocket::bind(SocketAddr::from((interface, 0)))?;
        socket.set_multicast_loop_v4(true)?;
        // TTL 1 keeps sACN on the local segment, which is what a lighting
        // network wants: multicast leaking onto a house network is how a venue
        // ends up with an unexplained flood.
        socket.set_multicast_ttl_v4(1)?;
        Ok(Self {
            socket,
            cid,
            name: name.to_owned(),
            priority: DEFAULT_PRIORITY,
            preview: false,
            sequence: BTreeMap::new(),
            sync_sequence: 0,
            destinations: BTreeMap::new(),
            port: PORT,
        })
    }

    /// Send to a port other than the standard 5568.
    ///
    /// Every real deployment uses 5568 and nothing else interoperates. This
    /// exists so a test can stand a receiver up on an ephemeral port and check
    /// what actually left the socket — the alternative is a test that asserts
    /// `send` returned `Ok`, which UDP will say whether or not anybody is
    /// listening, and which would therefore assert nothing.
    #[must_use]
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// The local address the socket is bound to.
    ///
    /// # Errors
    ///
    /// [`SacnError::Io`] if the socket cannot report it.
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }

    /// Set the per-packet priority for subsequent sends.
    pub fn set_priority(&mut self, priority: u8) {
        self.priority = priority.min(MAX_PRIORITY);
    }

    /// Mark this source's output as preview data.
    ///
    /// Visualizer-only output must set this, so a receiver on a live rig ignores
    /// it. A visualizer feed that forgets the flag drives the actual lights.
    pub fn set_preview(&mut self, preview: bool) {
        self.preview = preview;
    }

    /// Route a universe somewhere other than its multicast group.
    pub fn set_destination(&mut self, universe: u16, destination: Destination) {
        self.destinations.insert(universe, destination);
    }

    /// The next sequence number for a universe, advancing the counter.
    fn next_sequence(&mut self, universe: u16) -> u8 {
        let s = self.sequence.entry(universe).or_insert(0);
        *s = s.wrapping_add(1);
        *s
    }

    /// Send one universe.
    ///
    /// `sync_address` of zero means unsynchronized; any other value asks
    /// receivers to hold the data until a matching [`Source::send_sync`].
    ///
    /// # Errors
    ///
    /// [`SacnError::BadUniverse`] for a reserved universe number,
    /// [`SacnError::Io`] if the send fails.
    pub fn send(&mut self, universe: u16, slots: &[u8], sync_address: u16) -> Result<()> {
        if !is_valid_universe(universe) {
            return Err(SacnError::BadUniverse(universe));
        }
        let sequence = self.next_sequence(universe);
        let packet = DataPacket {
            cid: self.cid,
            source_name: self.name.clone(),
            priority: self.priority,
            sync_address,
            sequence,
            options: if self.preview {
                crate::packet::OPT_PREVIEW
            } else {
                0
            },
            universe,
            start_code: 0x00,
            slots: slots.to_vec(),
        };
        self.send_bytes(universe, &packet.encode())
    }

    /// Tell receivers to release everything held for a sync universe.
    ///
    /// # Errors
    ///
    /// [`SacnError::Io`] if the send fails.
    pub fn send_sync(&mut self, sync_address: u16) -> Result<()> {
        self.sync_sequence = self.sync_sequence.wrapping_add(1);
        let packet = SyncPacket {
            cid: self.cid,
            sequence: self.sync_sequence,
            sync_address,
        };
        self.send_bytes(sync_address, &packet.encode())
    }

    /// List the universes this source sends (E1.31 §8): one discovery packet a
    /// page, to the discovery universe. A source sends it every
    /// [`crate::discovery::INTERVAL`] seconds.
    ///
    /// # Errors
    ///
    /// [`SacnError::Io`] if a send fails.
    pub fn send_discovery(&self, universes: &[u16]) -> Result<()> {
        let mut list: Vec<u16> = universes
            .iter()
            .copied()
            .filter(|u| is_valid_universe(*u))
            .collect();
        list.sort_unstable();
        list.dedup();
        let mut result = Ok(());
        for page in crate::discovery::pages(self.cid, &self.name, &list) {
            let sent = self.send_bytes(crate::discovery::DISCOVERY_UNIVERSE, &page.encode());
            result = result.and(sent);
        }
        result
    }

    /// Announce that a universe's stream has ended.
    ///
    /// Three terminated packets are sent, as the standard advises: a receiver
    /// that misses one would otherwise hold the last look until its data-loss
    /// timeout expires, leaving the rig lit for two and a half seconds after the
    /// console stopped.
    ///
    /// # Errors
    ///
    /// [`SacnError::Io`] if a send fails.
    pub fn terminate(&mut self, universe: u16) -> Result<()> {
        let mut result = Ok(());
        for _ in 0..3 {
            let sequence = self.next_sequence(universe);
            let packet = DataPacket {
                cid: self.cid,
                source_name: self.name.clone(),
                priority: self.priority,
                sync_address: 0,
                sequence,
                options: crate::packet::OPT_TERMINATED,
                universe,
                start_code: 0x00,
                slots: Vec::new(),
            };
            result = result.and(self.send_bytes(universe, &packet.encode()));
        }
        result
    }

    /// Every destination is tried; the first that failed is the error.
    fn send_bytes(&self, universe: u16, bytes: &[u8]) -> Result<()> {
        if let Some(Destination::Unicast(addresses)) = self.destinations.get(&universe) {
            let mut result = Ok(());
            for a in addresses {
                let sent = self.socket.send_to(bytes, SocketAddr::new(*a, self.port));
                result = result.and(sent.map(|_| ()));
            }
            return Ok(result?);
        }
        let group = multicast_address(universe);
        self.socket
            .send_to(bytes, SocketAddr::from((group, self.port)))?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn cid() -> Cid {
        Cid::from_bytes([7u8; 16])
    }

    /// The byte order that breaks systems above universe 255.
    #[test]
    fn multicast_addresses_use_the_universe_bytes_in_order() {
        assert_eq!(multicast_address(1), Ipv4Addr::new(239, 255, 0, 1));
        assert_eq!(multicast_address(255), Ipv4Addr::new(239, 255, 0, 255));
        assert_eq!(
            multicast_address(256),
            Ipv4Addr::new(239, 255, 1, 0),
            "the high byte moves, which is where a byte-swapped implementation \
             starts failing"
        );
        assert_eq!(multicast_address(513), Ipv4Addr::new(239, 255, 2, 1));
        assert_eq!(multicast_address(63_999), Ipv4Addr::new(239, 255, 249, 255));
    }

    #[test]
    fn reserved_universes_are_refused() {
        assert!(!is_valid_universe(0));
        assert!(is_valid_universe(1));
        assert!(is_valid_universe(63_999));
        assert!(!is_valid_universe(64_000), "reserved by the standard");
        assert!(!is_valid_universe(65_535));
    }

    #[test]
    fn a_source_binds_and_reports_its_address() {
        let s = Source::bind(Ipv4Addr::LOCALHOST, cid(), "Test Console").expect("should bind");
        let addr = s.local_addr().expect("should have an address");
        assert_eq!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(addr.port(), 0, "an ephemeral port was assigned");
    }

    #[test]
    fn sending_a_reserved_universe_is_an_error_not_a_packet() {
        let mut s = Source::bind(Ipv4Addr::LOCALHOST, cid(), "x").unwrap();
        assert!(matches!(
            s.send(0, &[0; 512], 0),
            Err(SacnError::BadUniverse(0))
        ));
        assert!(matches!(
            s.send(64_000, &[0; 512], 0),
            Err(SacnError::BadUniverse(64_000))
        ));
    }

    /// Sequence counters are per universe. A shared counter looks fine until two
    /// universes are sent at different rates.
    #[test]
    fn sequence_numbers_are_tracked_per_universe() {
        let mut s = Source::bind(Ipv4Addr::LOCALHOST, cid(), "x").unwrap();
        assert_eq!(s.next_sequence(1), 1);
        assert_eq!(s.next_sequence(1), 2);
        assert_eq!(s.next_sequence(2), 1, "universe 2 counts separately");
        assert_eq!(s.next_sequence(1), 3);
    }

    #[test]
    fn sequence_numbers_wrap_rather_than_overflowing() {
        let mut s = Source::bind(Ipv4Addr::LOCALHOST, cid(), "x").unwrap();
        for _ in 0..255 {
            s.next_sequence(1);
        }
        assert_eq!(s.next_sequence(1), 0, "255 wraps to 0, not a panic");
        assert_eq!(s.next_sequence(1), 1);
    }

    #[test]
    fn priority_is_capped_and_preview_is_carried() {
        let mut s = Source::bind(Ipv4Addr::LOCALHOST, cid(), "x").unwrap();
        s.set_priority(255);
        assert_eq!(s.priority, MAX_PRIORITY);
        s.set_preview(true);
        assert!(s.preview);
    }

    #[test]
    fn a_universe_can_be_routed_to_unicast() {
        let mut s = Source::bind(Ipv4Addr::LOCALHOST, cid(), "x").unwrap();
        s.set_destination(
            5,
            Destination::Unicast(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
        );
        assert_eq!(
            s.destinations.get(&5),
            Some(&Destination::Unicast(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]))
        );
        assert_eq!(s.destinations.get(&6), None, "others stay multicast");
    }
}
