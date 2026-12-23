// SPDX-License-Identifier: MIT
//! Receiving sACN, without a socket: datagrams in, classified results out.
//!
//! * **Classification first.** A datagram without the ACN identifier is
//!   ordinary traffic on a shared network and is only counted; one with it
//!   that is wrong is a fault worth chasing. Conflating them logs noise.
//! * **Sequence numbers per source and universe**, compared with wrapping
//!   arithmetic ([`sequence_accepted`]).
//! * **Preview data** is ignored unless the receiver is a visualizer.
//! * **Only start code zero is levels.** Text, test data and other start codes
//!   share the universe and its sequence, and are handed over as what they are.
//! * **A terminated stream** ends at once, rather than holding its look for
//!   the full timeout.
//! * **Every source is listed** — name, CID, address, priority, universes —
//!   including those at priority zero, which are listed but not used. "Who
//!   else is sending universe 4?" is the most common question on site.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use crate::discovery::DiscoveryPacket;
use crate::error::SacnError;
use crate::packet::{
    ACN_PID, Cid, DataPacket, SyncPacket, VECTOR_EXT_DISCOVERY, VECTOR_EXT_SYNC, VECTOR_ROOT_DATA,
    VECTOR_ROOT_EXTENDED, be32, sequence_accepted,
};

/// Seconds without a packet before a stream is lost (E1.31 §6.7.1).
pub const NETWORK_DATA_LOSS: f64 = 2.5;

/// Seconds without a packet before a source is taken as gone: two discovery
/// intervals and a margin. See [`Receiver::forget`].
pub const SOURCE_GONE: f64 = 2.0 * crate::discovery::INTERVAL + 5.0;

/// Start code for levels.
pub const START_CODE_LEVELS: u8 = 0x00;

/// Start code for per-slot priority.
pub const START_CODE_PRIORITY: u8 = 0xDD;

/// What a datagram was.
#[derive(Clone, Debug, PartialEq)]
pub enum Received {
    /// Not sACN: ordinary traffic.
    NotSacn,
    /// sACN, but wrong. A fault.
    Malformed(String),
    /// Our own packet, looped back.
    Own,
    /// Levels for a universe.
    Levels {
        /// Who.
        cid: Cid,
        /// Which universe.
        universe: u16,
        /// Per-packet priority; zero is "do not use".
        priority: u8,
        /// Hold these until this sync universe's sync packet; zero for none.
        sync_address: u16,
        /// The slots.
        slots: Vec<u8>,
    },
    /// Per-slot priority for a universe (start code `0xDD`).
    SlotPriority {
        /// Who.
        cid: Cid,
        /// Which universe.
        universe: u16,
        /// One priority per slot.
        priorities: Vec<u8>,
    },
    /// Data with another start code: text, test data, a manufacturer's own.
    /// Not levels.
    OtherData {
        /// Who.
        cid: Cid,
        /// Which universe.
        universe: u16,
        /// The start code.
        start_code: u8,
        /// The bytes after it.
        data: Vec<u8>,
    },
    /// Dropped as a duplicate or a straggler:
    /// [`Receiver::last_out_of_order`] says whose.
    OutOfOrder,
    /// Preview data, not for a live rig.
    Preview,
    /// The source ended this stream.
    Terminated {
        /// Who.
        cid: Cid,
        /// Which universe.
        universe: u16,
    },
    /// Release data held for a sync universe.
    Sync {
        /// Who.
        cid: Cid,
        /// The sync universe.
        sync_address: u16,
    },
    /// A page of a source's universe list.
    Discovery(DiscoveryPacket),
}

/// A source, as far as the receiver has seen it.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceInfo {
    /// Identity.
    pub cid: Cid,
    /// Its name.
    pub name: String,
    /// Where its last packet came from.
    pub address: Option<IpAddr>,
    /// Universes it has sent data on.
    pub universes: BTreeSet<u16>,
    /// Universes it says it sends, from discovery.
    pub announced: BTreeSet<u16>,
    /// Its last per-packet priority.
    pub priority: u8,
    /// When it was last heard.
    pub last_seen: f64,
    /// Packets accepted.
    pub packets: u64,
    /// Packets dropped out of order.
    pub dropped: u64,
}

#[derive(Clone, Copy, Debug)]
struct Stream {
    sequence: u8,
    last_seen: f64,
}

/// The receiver's state.
#[derive(Clone, Debug)]
pub struct Receiver {
    /// Our own CID, to recognize our packets coming back.
    pub own: Option<Cid>,
    /// Accept preview data: for a visualizer, never for a live rig.
    pub accept_preview: bool,
    /// Seconds before a silent stream is lost.
    pub timeout: f64,
    streams: BTreeMap<(Cid, u16), Stream>,
    sources: BTreeMap<Cid, SourceInfo>,
    /// Datagrams that were not sACN.
    pub not_sacn: u64,
    /// Datagrams that were sACN and malformed.
    pub malformed: u64,
    out_of_order: Option<(Cid, u16)>,
}

impl Default for Receiver {
    fn default() -> Self {
        Self {
            own: None,
            accept_preview: false,
            timeout: NETWORK_DATA_LOSS,
            streams: BTreeMap::new(),
            sources: BTreeMap::new(),
            not_sacn: 0,
            malformed: 0,
            out_of_order: None,
        }
    }
}

impl Receiver {
    /// A datagram arrived at time `t` from `from`.
    pub fn datagram(&mut self, t: f64, from: Option<IpAddr>, bytes: &[u8]) -> Received {
        if bytes.get(4..16) != Some(&ACN_PID[..]) {
            self.not_sacn += 1;
            return Received::NotSacn;
        }
        let result = match (be32(bytes, 18), be32(bytes, 40)) {
            (Ok(VECTOR_ROOT_DATA), _) => DataPacket::decode(bytes).map(|p| self.data(t, from, p)),
            (Ok(VECTOR_ROOT_EXTENDED), Ok(VECTOR_EXT_SYNC)) => {
                SyncPacket::decode(bytes).map(|p| self.sync(p))
            }
            (Ok(VECTOR_ROOT_EXTENDED), Ok(VECTOR_EXT_DISCOVERY)) => {
                DiscoveryPacket::decode(bytes).map(|p| self.discovery(t, from, p))
            }
            (Err(e), _) | (_, Err(e)) => Err(e),
            (Ok(root), Ok(framing)) => Err(SacnError::Malformed {
                what: "vector",
                why: format!("root {root:#x}, framing {framing:#x}"),
            }),
        };
        result.unwrap_or_else(|e| {
            self.malformed += 1;
            Received::Malformed(e.to_string())
        })
    }

    fn source(&mut self, t: f64, from: Option<IpAddr>, cid: Cid, name: &str) -> &mut SourceInfo {
        let s = self.sources.entry(cid).or_insert_with(|| SourceInfo {
            cid,
            name: String::new(),
            address: None,
            universes: BTreeSet::new(),
            announced: BTreeSet::new(),
            priority: 0,
            last_seen: t,
            packets: 0,
            dropped: 0,
        });
        name.clone_into(&mut s.name);
        s.address = from.or(s.address);
        s.last_seen = t;
        s
    }

    fn data(&mut self, t: f64, from: Option<IpAddr>, p: DataPacket) -> Received {
        if self.own == Some(p.cid) {
            return Received::Own;
        }
        if p.is_preview() && !self.accept_preview {
            return Received::Preview;
        }
        let key = (p.cid, p.universe);
        let fresh = self
            .streams
            .get(&key)
            .is_none_or(|s| t - s.last_seen > self.timeout);
        let accepted = fresh
            || self
                .streams
                .get(&key)
                .is_some_and(|s| sequence_accepted(p.sequence, s.sequence));
        let source = self.source(t, from, p.cid, &p.source_name);
        if !accepted {
            source.dropped += 1;
            self.out_of_order = Some(key);
            return Received::OutOfOrder;
        }
        source.packets += 1;
        source.universes.insert(p.universe);
        if p.start_code == START_CODE_LEVELS {
            source.priority = p.priority;
        }
        if p.is_terminated() {
            self.streams.remove(&key);
            return Received::Terminated {
                cid: p.cid,
                universe: p.universe,
            };
        }
        self.streams.insert(
            key,
            Stream {
                sequence: p.sequence,
                last_seen: t,
            },
        );
        match p.start_code {
            START_CODE_LEVELS => Received::Levels {
                cid: p.cid,
                universe: p.universe,
                priority: p.priority,
                sync_address: p.sync_address,
                slots: p.slots,
            },
            START_CODE_PRIORITY => Received::SlotPriority {
                cid: p.cid,
                universe: p.universe,
                priorities: p.slots,
            },
            start_code => Received::OtherData {
                cid: p.cid,
                universe: p.universe,
                start_code,
                data: p.slots,
            },
        }
    }

    fn sync(&mut self, p: SyncPacket) -> Received {
        if self.own == Some(p.cid) {
            return Received::Own;
        }
        Received::Sync {
            cid: p.cid,
            sync_address: p.sync_address,
        }
    }

    fn discovery(&mut self, t: f64, from: Option<IpAddr>, p: DiscoveryPacket) -> Received {
        if self.own == Some(p.cid) {
            return Received::Own;
        }
        let s = self.source(t, from, p.cid, &p.source_name);
        if p.page == 0 {
            s.announced.clear();
        }
        s.announced.extend(p.universes.iter().copied());
        Received::Discovery(p)
    }

    /// Streams silent past the timeout at `t`: each is lost once, and
    /// forgotten.
    pub fn expire(&mut self, t: f64) -> Vec<(Cid, u16)> {
        let gone: Vec<(Cid, u16)> = self
            .streams
            .iter()
            .filter(|(_, s)| t - s.last_seen > self.timeout)
            .map(|(k, _)| *k)
            .collect();
        for k in &gone {
            self.streams.remove(k);
        }
        gone
    }

    /// Whose packet the last [`Received::OutOfOrder`] was: its source and
    /// universe.
    #[must_use]
    pub fn last_out_of_order(&self) -> Option<(Cid, u16)> {
        self.out_of_order
    }

    /// Forget sources not heard from for `silent` seconds at `t` —
    /// [`SOURCE_GONE`] covers one that only announces its universes. Returns
    /// them. Until this is called every source stays listed.
    pub fn forget(&mut self, t: f64, silent: f64) -> Vec<SourceInfo> {
        let gone: Vec<Cid> = self
            .sources
            .values()
            .filter(|s| t - s.last_seen > silent)
            .map(|s| s.cid)
            .collect();
        self.streams.retain(|(cid, _), _| !gone.contains(cid));
        gone.iter()
            .filter_map(|cid| self.sources.remove(cid))
            .collect()
    }

    /// Every source heard and not forgotten.
    pub fn sources(&self) -> impl Iterator<Item = &SourceInfo> {
        self.sources.values()
    }

    /// The other sources live on a universe at `t` — not us, priority zero
    /// included. The answer to "who else is sending universe 4?".
    #[must_use]
    pub fn sources_on(&self, universe: u16, t: f64) -> Vec<&SourceInfo> {
        self.sources
            .values()
            .filter(|s| Some(s.cid) != self.own)
            .filter(|s| {
                self.streams
                    .get(&(s.cid, universe))
                    .is_some_and(|st| t - st.last_seen <= self.timeout)
            })
            .collect()
    }
}
