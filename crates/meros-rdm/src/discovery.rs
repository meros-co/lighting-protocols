// SPDX-License-Identifier: Apache-2.0
//! Discovery on the wire (19 §2.2).
//!
//! The answer to `DISC_UNIQUE_BRANCH` is **not** an RDM message. Every device
//! in the branch answers at once with no break, so the answer is built to
//! survive and reveal a collision: up to seven `0xFE` preamble bytes, a `0xAA`
//! separator, then each byte of the UID twice — once `OR`ed with `0xAA`, once
//! with `0x55` — and a checksum over those twelve encoded bytes, encoded the
//! same way. `AND`ing the pair gives the byte back.

use crate::packet::{CommandClass, Packet, checksum};
use crate::pid;
use crate::uid::RdmUid;

/// The preamble byte.
pub const PREAMBLE: u8 = 0xFE;
/// The byte after the preamble.
pub const SEPARATOR: u8 = 0xAA;
/// The longest preamble a responder sends.
pub const MAX_PREAMBLE: usize = 7;

/// An answer to a branch that cannot be trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryError {
    /// More preamble than a responder sends.
    Preamble,
    /// No separator after the preamble.
    NoSeparator,
    /// Too short to hold a UID and checksum.
    Short,
    /// A byte pair that is not a valid encoding: a collision.
    Encoding,
    /// The checksum does not match: a collision, usually.
    Checksum,
}

/// A responder's answer to a branch.
#[must_use]
pub fn encode_response(uid: RdmUid, preamble: usize) -> Vec<u8> {
    let mut b = vec![PREAMBLE; preamble.min(MAX_PREAMBLE)];
    b.push(SEPARATOR);
    let euid: Vec<u8> = uid
        .to_bytes()
        .iter()
        .flat_map(|&x| [x | 0xAA, x | 0x55])
        .collect();
    let [hi, lo] = checksum(&euid).to_be_bytes();
    b.extend_from_slice(&euid);
    b.extend_from_slice(&[hi | 0xAA, hi | 0x55, lo | 0xAA, lo | 0x55]);
    b
}

/// Read an answer to a branch. A clean decode does not prove a single
/// responder: the caller must still check the UID is in the branch it asked.
///
/// # Errors
/// [`DiscoveryError`].
pub fn decode_response(b: &[u8]) -> Result<RdmUid, DiscoveryError> {
    let preamble = b.iter().take_while(|&&x| x == PREAMBLE).count();
    if preamble > MAX_PREAMBLE {
        return Err(DiscoveryError::Preamble);
    }
    let rest = b.get(preamble..).unwrap_or(&[]);
    if rest.first() != Some(&SEPARATOR) {
        return Err(DiscoveryError::NoSeparator);
    }
    let body = rest.get(1..17).ok_or(DiscoveryError::Short)?;
    let mut decoded = [0_u8; 8];
    for (out, pair) in decoded.iter_mut().zip(body.chunks_exact(2)) {
        let &[a, b] = pair else {
            return Err(DiscoveryError::Short);
        };
        if a & 0xAA != 0xAA || b & 0x55 != 0x55 {
            return Err(DiscoveryError::Encoding);
        }
        *out = a & b;
    }
    let [m0, m1, d0, d1, d2, d3, hi, lo] = decoded;
    let euid = body.get(..12).ok_or(DiscoveryError::Short)?;
    if checksum(euid) != u16::from_be_bytes([hi, lo]) {
        return Err(DiscoveryError::Checksum);
    }
    Ok(RdmUid::from_bytes([m0, m1, d0, d1, d2, d3]))
}

/// `DISC_UNIQUE_BRANCH` over `lower..=upper`, to every device.
#[must_use]
pub fn branch(lower: RdmUid, upper: RdmUid) -> Packet {
    let mut data = lower.to_bytes().to_vec();
    data.extend_from_slice(&upper.to_bytes());
    Packet::request(
        CommandClass::Discovery,
        RdmUid::ALL,
        pid::DISC_UNIQUE_BRANCH,
        data,
    )
}

/// The range a `DISC_UNIQUE_BRANCH` asks about.
#[must_use]
pub fn branch_range(p: &Packet) -> Option<(RdmUid, RdmUid)> {
    Some((RdmUid::read(&p.data)?, RdmUid::read(p.data.get(6..)?)?))
}

/// `DISC_MUTE` or `DISC_UN_MUTE` to one device, or to all.
#[must_use]
pub fn mute(to: RdmUid, mute: bool) -> Packet {
    let pid = if mute {
        pid::DISC_MUTE
    } else {
        pid::DISC_UN_MUTE
    };
    Packet::request(CommandClass::Discovery, to, pid, Vec::new())
}

/// The control field of a mute response: bits set for what the device is.
pub mod control {
    /// A proxy that manages other devices.
    pub const MANAGED_PROXY: u16 = 1 << 0;
    /// It has sub-devices.
    pub const SUB_DEVICE: u16 = 1 << 1;
    /// It is running its boot loader.
    pub const BOOT_LOADER: u16 = 1 << 2;
    /// It is reached through a proxy.
    pub const PROXIED: u16 = 1 << 3;
}

/// The answer to `DISC_MUTE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MuteResponse {
    /// See [`control`].
    pub control: u16,
    /// A device with several ports names its primary UID here.
    pub binding: Option<RdmUid>,
}

impl MuteResponse {
    /// Encode.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = self.control.to_be_bytes().to_vec();
        if let Some(uid) = self.binding {
            b.extend_from_slice(&uid.to_bytes());
        }
        b
    }

    /// Decode; a response without a control field reads as zero.
    #[must_use]
    pub fn decode(b: &[u8]) -> Self {
        Self {
            control: match b {
                &[hi, lo, ..] => u16::from_be_bytes([hi, lo]),
                _ => 0,
            },
            binding: b.get(2..).and_then(RdmUid::read),
        }
    }
}
