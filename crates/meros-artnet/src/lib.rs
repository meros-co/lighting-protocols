// SPDX-License-Identifier: AGPL-3.0-only
//! **Art-Net 4** packets (Artistic Licence).
//!
//! AGPL-3.0-only and standalone — no dependencies beyond `std`.
//!
//! * [`address`] — 15-bit Port-Addresses: net, sub-net, universe.
//! * [`dmx`] — `ArtDmx`, `ArtNzs` for other start codes, `ArtSync`, and the
//!   specification's rate rule.
//! * [`poll`] — `ArtPoll`, `ArtPollReply` one per logical port with
//!   `BindIndex`, and the node table that reports overlapping Port-Addresses.
//! * [`rdm`] — RDM over Art-Net: `ArtTodRequest`, `ArtTodData` with the
//!   blocks of a big table put back together, `ArtTodControl` and `ArtRdm`.
//! * [`trigger`] — `ArtTrigger`.
//! * [`ArtTimeCode`] — timecode.
//! * [`classify`] — which packet a datagram is.
//!
//! Every Art-Net packet starts with the eight-byte ID `Art-Net\0` and a
//! little-endian opcode; most then carry the protocol version, big-endian.

pub mod address;
pub mod dmx;
pub mod poll;
pub mod rdm;
pub mod trigger;
mod wire;

pub use address::PortAddress;

/// The packet ID every Art-Net packet starts with.
pub const ID: [u8; 8] = *b"Art-Net\0";

/// The protocol version this crate speaks.
pub const PROTOCOL_VERSION: u16 = 14;

/// The `ArtTimeCode` opcode.
pub const OP_TIME_CODE: u16 = 0x9700;

/// The timecode kind `ArtTimeCode` carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimecodeKind {
    /// Film, 24 fps.
    Film,
    /// EBU, 25 fps.
    Ebu,
    /// DF, 29.97 fps drop-frame.
    DropFrame,
    /// SMPTE, 30 fps.
    Smpte,
}

impl TimecodeKind {
    fn code(self) -> u8 {
        match self {
            Self::Film => 0,
            Self::Ebu => 1,
            Self::DropFrame => 2,
            Self::Smpte => 3,
        }
    }

    fn of(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Film,
            1 => Self::Ebu,
            2 => Self::DropFrame,
            3 => Self::Smpte,
            _ => return None,
        })
    }

    /// Frames per labelled second.
    #[must_use]
    pub fn nominal(self) -> u8 {
        match self {
            Self::Film => 24,
            Self::Ebu => 25,
            Self::DropFrame | Self::Smpte => 30,
        }
    }
}

/// An `ArtTimeCode` packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtTimeCode {
    /// Which timecode stream, for senders that carry several (Art-Net 4). `0`
    /// is the master.
    pub stream: u8,
    /// Frames.
    pub frames: u8,
    /// Seconds.
    pub seconds: u8,
    /// Minutes.
    pub minutes: u8,
    /// Hours.
    pub hours: u8,
    /// The rate.
    pub kind: TimecodeKind,
}

/// Why a packet was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketError {
    /// Not an Art-Net packet, or too short.
    NotArtNet,
    /// Art-Net, but a different opcode.
    OtherOpcode(u16),
    /// A protocol version older than 14.
    OldVersion(u16),
    /// A field out of range.
    Invalid,
}

impl ArtTimeCode {
    /// The packet's length on the wire.
    pub const LEN: usize = 19;

    /// Encode.
    #[must_use]
    pub fn encode(&self) -> [u8; Self::LEN] {
        let [op_lo, op_hi] = OP_TIME_CODE.to_le_bytes();
        let [ver_hi, ver_lo] = PROTOCOL_VERSION.to_be_bytes();
        let [i0, i1, i2, i3, i4, i5, i6, i7] = ID;
        [
            i0,
            i1,
            i2,
            i3,
            i4,
            i5,
            i6,
            i7,
            op_lo,
            op_hi,
            ver_hi,
            ver_lo,
            0,
            self.stream,
            self.frames,
            self.seconds,
            self.minutes,
            self.hours,
            self.kind.code(),
        ]
    }

    /// Decode, checking the ID, opcode, version and field ranges.
    ///
    /// # Errors
    /// [`PacketError`] saying what was wrong.
    pub fn decode(packet: &[u8]) -> Result<Self, PacketError> {
        let [
            i0,
            i1,
            i2,
            i3,
            i4,
            i5,
            i6,
            i7,
            op_lo,
            op_hi,
            ver_hi,
            ver_lo,
            _,
            stream,
            frames,
            seconds,
            minutes,
            hours,
            kind,
            ..,
        ] = packet
        else {
            return Err(PacketError::NotArtNet);
        };
        if [*i0, *i1, *i2, *i3, *i4, *i5, *i6, *i7] != ID {
            return Err(PacketError::NotArtNet);
        }
        let op = u16::from_le_bytes([*op_lo, *op_hi]);
        if op != OP_TIME_CODE {
            return Err(PacketError::OtherOpcode(op));
        }
        let version = u16::from_be_bytes([*ver_hi, *ver_lo]);
        if version < PROTOCOL_VERSION {
            return Err(PacketError::OldVersion(version));
        }
        let kind = TimecodeKind::of(*kind).ok_or(PacketError::Invalid)?;
        if *frames >= kind.nominal() || *seconds > 59 || *minutes > 59 || *hours > 23 {
            return Err(PacketError::Invalid);
        }
        Ok(Self {
            stream: *stream,
            frames: *frames,
            seconds: *seconds,
            minutes: *minutes,
            hours: *hours,
            kind,
        })
    }
}

/// What an Art-Net datagram is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    /// `ArtDmx` or `ArtNzs`.
    Dmx(dmx::ArtDmx),
    /// `ArtSync`.
    Sync,
    /// `ArtPoll`.
    Poll(poll::ArtPoll),
    /// `ArtPollReply`.
    PollReply(Box<poll::ArtPollReply>),
    /// `ArtTodRequest`.
    TodRequest(rdm::ArtTodRequest),
    /// `ArtTodData`.
    TodData(Box<rdm::ArtTodData>),
    /// `ArtTodControl`.
    TodControl(rdm::ArtTodControl),
    /// `ArtRdm`.
    Rdm(rdm::ArtRdm),
    /// `ArtTimeCode`.
    TimeCode(ArtTimeCode),
    /// `ArtTrigger`.
    Trigger(trigger::ArtTrigger),
    /// Art-Net, with an opcode this crate does not decode.
    Other(u16),
}

/// Classify and decode a datagram.
///
/// # Errors
/// [`PacketError::NotArtNet`] for other traffic; otherwise what was wrong with
/// the Art-Net packet.
pub fn classify(b: &[u8]) -> Result<Packet, PacketError> {
    Ok(match wire::opcode(b)? {
        dmx::OP_DMX | dmx::OP_NZS => Packet::Dmx(dmx::ArtDmx::decode(b)?),
        dmx::OP_SYNC if dmx::is_sync(b) => Packet::Sync,
        poll::OP_POLL => Packet::Poll(poll::ArtPoll::decode(b)?),
        poll::OP_POLL_REPLY => Packet::PollReply(Box::new(poll::ArtPollReply::decode(b)?)),
        rdm::OP_TOD_REQUEST => Packet::TodRequest(rdm::ArtTodRequest::decode(b)?),
        rdm::OP_TOD_DATA => Packet::TodData(Box::new(rdm::ArtTodData::decode(b)?)),
        rdm::OP_TOD_CONTROL => Packet::TodControl(rdm::ArtTodControl::decode(b)?),
        rdm::OP_RDM => Packet::Rdm(rdm::ArtRdm::decode(b)?),
        OP_TIME_CODE => Packet::TimeCode(ArtTimeCode::decode(b)?),
        trigger::OP_TRIGGER => Packet::Trigger(trigger::ArtTrigger::decode(b)?),
        op => Packet::Other(op),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn tc() -> ArtTimeCode {
        ArtTimeCode {
            stream: 0,
            frames: 24,
            seconds: 59,
            minutes: 9,
            hours: 13,
            kind: TimecodeKind::Ebu,
        }
    }

    #[test]
    fn time_code_round_trips() {
        let bytes = tc().encode();
        assert_eq!(&bytes[..8], b"Art-Net\0");
        assert_eq!((bytes[8], bytes[9]), (0x00, 0x97), "opcode little-endian");
        assert_eq!((bytes[10], bytes[11]), (0, 14), "version big-endian");
        assert_eq!(ArtTimeCode::decode(&bytes), Ok(tc()));
    }

    #[test]
    fn bad_packets_are_refused() {
        let good = tc().encode();
        assert_eq!(
            ArtTimeCode::decode(&good[..10]),
            Err(PacketError::NotArtNet)
        );
        let mut b = good;
        b[0] = b'X';
        assert_eq!(ArtTimeCode::decode(&b), Err(PacketError::NotArtNet));
        let mut b = good;
        b[9] = 0x50;
        assert_eq!(
            ArtTimeCode::decode(&b),
            Err(PacketError::OtherOpcode(0x5000))
        );
        let mut b = good;
        b[11] = 13;
        assert_eq!(ArtTimeCode::decode(&b), Err(PacketError::OldVersion(13)));
        let mut b = good;
        b[14] = 25;
        assert_eq!(
            ArtTimeCode::decode(&b),
            Err(PacketError::Invalid),
            "25 frames at EBU"
        );
        let mut b = good;
        b[18] = 4;
        assert_eq!(ArtTimeCode::decode(&b), Err(PacketError::Invalid));
    }
}
