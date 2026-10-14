// SPDX-License-Identifier: AGPL-3.0-only
//! Universe discovery (E1.31 §8): a source lists, every ten seconds, the
//! universes it is sending, so a receiver can find them without being told.
//!
//! ```text
//! Root layer        0   as a data packet, root vector 0x08 (extended)
//! Framing layer    38   flags|length, vector 0x02 (discovery), source name (64),
//!                 108   reserved (4)
//! Discovery layer 112   flags|length, vector 0x01 (universe list)
//!                 118   page, last page
//!                 120   universes, two bytes each, ascending, at most 512
//! ```

use crate::error::{Result, SacnError};
use crate::packet::{
    ACN_PID, Cid, VECTOR_DISCOVERY_LIST, VECTOR_EXT_DISCOVERY, VECTOR_ROOT_EXTENDED, be16, be32,
    fixed_name, pdu_flags,
};

/// Seconds between discovery announcements.
pub const INTERVAL: f64 = 10.0;

/// Universes one page lists.
pub const PER_PAGE: usize = 512;

/// The universe discovery universe: where discovery is multicast.
pub const DISCOVERY_UNIVERSE: u16 = 64_214;

/// One page of a source's universe list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryPacket {
    /// Sender identity.
    pub cid: Cid,
    /// Its name.
    pub source_name: String,
    /// This page, from zero.
    pub page: u8,
    /// The last page.
    pub last_page: u8,
    /// Universes on this page, ascending.
    pub universes: Vec<u16>,
}

/// The pages announcing `universes`: sorted, deduplicated, 512 to a page.
/// An empty list is one empty page, so a source sending nothing still says so.
#[must_use]
pub fn pages(cid: Cid, source_name: &str, universes: &[u16]) -> Vec<DiscoveryPacket> {
    let mut all = universes.to_vec();
    all.sort_unstable();
    all.dedup();
    let chunks: Vec<Vec<u16>> = if all.is_empty() {
        vec![Vec::new()]
    } else {
        all.chunks(PER_PAGE).map(<[u16]>::to_vec).collect()
    };
    let last = u8::try_from(chunks.len().saturating_sub(1)).unwrap_or(u8::MAX);
    chunks
        .into_iter()
        .zip(0..=u8::MAX)
        .map(|(universes, page)| DiscoveryPacket {
            cid,
            source_name: source_name.to_owned(),
            page,
            last_page: last,
            universes,
        })
        .collect()
}

impl DiscoveryPacket {
    /// Encode onto the wire.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let n = self.universes.len().min(PER_PAGE);
        let total = 120 + 2 * n;
        let mut b = Vec::with_capacity(total);
        b.extend_from_slice(&0x0010u16.to_be_bytes());
        b.extend_from_slice(&0x0000u16.to_be_bytes());
        b.extend_from_slice(&ACN_PID);
        b.extend_from_slice(&pdu_flags(total - 16));
        b.extend_from_slice(&VECTOR_ROOT_EXTENDED.to_be_bytes());
        b.extend_from_slice(&self.cid.0);
        b.extend_from_slice(&pdu_flags(total - 38));
        b.extend_from_slice(&VECTOR_EXT_DISCOVERY.to_be_bytes());
        b.extend_from_slice(&fixed_name(&self.source_name));
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&pdu_flags(total - 112));
        b.extend_from_slice(&VECTOR_DISCOVERY_LIST.to_be_bytes());
        b.push(self.page);
        b.push(self.last_page);
        for u in self.universes.iter().take(n) {
            b.extend_from_slice(&u.to_be_bytes());
        }
        b
    }

    /// Decode from the wire.
    ///
    /// # Errors
    /// [`SacnError::NotE131`], [`SacnError::Truncated`] or
    /// [`SacnError::Malformed`].
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.get(4..16) != Some(&ACN_PID[..]) {
            return Err(SacnError::NotE131);
        }
        if b.len() < 120 {
            return Err(SacnError::Truncated);
        }
        if be32(b, 18)? != VECTOR_ROOT_EXTENDED || be32(b, 40)? != VECTOR_EXT_DISCOVERY {
            return Err(SacnError::Malformed {
                what: "vector",
                why: "not a universe discovery packet".to_owned(),
            });
        }
        if be32(b, 114)? != VECTOR_DISCOVERY_LIST {
            return Err(SacnError::Malformed {
                what: "discovery vector",
                why: "not a universe list".to_owned(),
            });
        }
        let mut cid = [0u8; 16];
        cid.copy_from_slice(b.get(22..38).ok_or(SacnError::Truncated)?);
        let name = b.get(44..108).ok_or(SacnError::Truncated)?;
        let end = name.iter().position(|c| *c == 0).unwrap_or(64);
        let count = (b.len() - 120) / 2;
        let universes = (0..count.min(PER_PAGE))
            .map(|i| be16(b, 120 + 2 * i))
            .collect::<Result<Vec<u16>>>()?;
        if universes.windows(2).any(|w| w.first() >= w.get(1)) {
            return Err(SacnError::Malformed {
                what: "universe list",
                why: "not in ascending order".to_owned(),
            });
        }
        Ok(Self {
            cid: Cid(cid),
            source_name: String::from_utf8_lossy(name.get(..end).unwrap_or(&[])).into_owned(),
            page: *b.get(118).ok_or(SacnError::Truncated)?,
            last_page: *b.get(119).ok_or(SacnError::Truncated)?,
            universes,
        })
    }
}
