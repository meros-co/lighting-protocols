// SPDX-License-Identifier: AGPL-3.0-only
//! The packets that carry DMX: `ArtDmx`, `ArtNzs` for other start codes, and
//! `ArtSync` to release a frame on every port at once.

use crate::PacketError;
use crate::address::PortAddress;
use crate::wire::{byte, check, header};

/// `ArtDmx`.
pub const OP_DMX: u16 = 0x5000;
/// `ArtNzs`.
pub const OP_NZS: u16 = 0x5100;
/// `ArtSync`.
pub const OP_SYNC: u16 = 0x5200;

/// Frames a second the specification allows for unchanged data.
pub const MAX_REFRESH_HZ: f64 = 44.0;

/// DMX for one Port-Address: `ArtDmx` for start code zero, `ArtNzs`
/// otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtDmx {
    /// `1..=255`, wrapping; zero means the sender does not sequence.
    pub sequence: u8,
    /// The physical input port the data came from, for information.
    pub physical: u8,
    /// Where it goes.
    pub port: PortAddress,
    /// The start code: zero for dimmer data.
    pub start_code: u8,
    /// The slots.
    pub slots: Vec<u8>,
}

impl ArtDmx {
    /// Encode. `ArtDmx` must carry an even number of slots, from 2 to 512, so
    /// an odd or too-short frame is padded with a zero; more than a universe
    /// is cut to one.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut slots = self.slots.clone();
        slots.truncate(512);
        let nzs = self.start_code != 0;
        if !nzs {
            let even = slots.len().max(2).div_ceil(2) * 2;
            slots.resize(even, 0);
        } else if slots.is_empty() {
            slots.push(0);
        }
        let mut b = header(if nzs { OP_NZS } else { OP_DMX });
        b.push(self.sequence);
        b.push(if nzs { self.start_code } else { self.physical });
        b.push(self.port.sub_uni());
        b.push(self.port.net());
        b.extend_from_slice(&u16::try_from(slots.len()).unwrap_or(512).to_be_bytes());
        b.extend_from_slice(&slots);
        b
    }

    /// Decode either `ArtDmx` or `ArtNzs`.
    ///
    /// # Errors
    /// [`PacketError`]: not Art-Net, another opcode, an old version, or a
    /// length the packet does not hold or the standard does not allow.
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        let nzs = check(b, OP_NZS).is_ok();
        if !nzs {
            check(b, OP_DMX)?;
        }
        let len = usize::from(u16::from_be_bytes([byte(b, 16)?, byte(b, 17)?]));
        let bad_length = if nzs {
            !(1..=512).contains(&len)
        } else {
            !(2..=512).contains(&len) || len % 2 != 0
        };
        if bad_length {
            return Err(PacketError::Invalid);
        }
        let slots = b.get(18..18 + len).ok_or(PacketError::Invalid)?.to_vec();
        let port = PortAddress::new(u16::from_be_bytes([byte(b, 15)? & 0x7F, byte(b, 14)?]))
            .ok_or(PacketError::Invalid)?;
        Ok(Self {
            sequence: byte(b, 12)?,
            physical: if nzs { 0 } else { byte(b, 13)? },
            port,
            start_code: if nzs { byte(b, 13)? } else { 0 },
            slots,
        })
    }
}

/// `ArtSync`: release every port's staged frame together.
#[must_use]
pub fn art_sync() -> Vec<u8> {
    let mut b = header(OP_SYNC);
    b.extend_from_slice(&[0, 0]);
    b
}

/// Whether a packet is an `ArtSync`.
#[must_use]
pub fn is_sync(b: &[u8]) -> bool {
    check(b, OP_SYNC).is_ok() && b.len() >= 14
}

/// The specification's rate rule for one Port-Address: changed data goes at
/// once; unchanged data no more often than [`MAX_REFRESH_HZ`], and — so a
/// receiver that missed a frame still converges — at least every `keepalive`
/// seconds.
#[derive(Clone, Debug)]
pub struct DmxPacer {
    /// Seconds between repeats of unchanged data.
    pub keepalive: f64,
    last: Option<(f64, Vec<u8>)>,
}

impl Default for DmxPacer {
    fn default() -> Self {
        Self {
            keepalive: 1.0,
            last: None,
        }
    }
}

impl DmxPacer {
    /// A pacer with its own keep-alive; never faster than 44 Hz whatever it
    /// is.
    #[must_use]
    pub fn with_keepalive(keepalive: f64) -> Self {
        Self {
            keepalive,
            last: None,
        }
    }

    /// Whether to send `slots` at time `t`. Records the send when it says yes.
    pub fn should_send(&mut self, t: f64, slots: &[u8]) -> bool {
        let send = match &self.last {
            None => true,
            Some((at, last)) => {
                let since = t - at;
                if last.as_slice() == slots {
                    since >= self.keepalive.max(1.0 / MAX_REFRESH_HZ)
                } else {
                    true
                }
            }
        };
        if send {
            self.last = Some((t, slots.to_vec()));
        }
        send
    }
}
