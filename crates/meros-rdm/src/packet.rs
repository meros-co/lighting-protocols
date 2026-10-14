// SPDX-License-Identifier: AGPL-3.0-only
//! The E1.20 message: a 24-byte header, up to 231 bytes of parameter data, and
//! a 16-bit additive checksum.
//!
//! ```text
//! 0  start code 0xCC     1  sub-start code 0x01    2  message length
//! 3  destination UID     9  source UID            15  transaction number
//! 16 port ID / response type                      17  message count
//! 18 sub-device          20 command class         21  parameter ID
//! 23 parameter data length                        24  parameter data
//!    checksum: the sum of every byte before it, big-endian
//! ```

use crate::uid::RdmUid;

/// RDM's DMX start code.
pub const START_CODE: u8 = 0xCC;
/// The sub-start code for E1.20 messages.
pub const SUB_START_CODE: u8 = 0x01;
/// The header, up to the parameter data.
pub const HEADER_LEN: usize = 24;
/// The most parameter data one message carries.
pub const MAX_PDL: usize = 231;
/// The root device.
pub const ROOT: u16 = 0;
/// Every sub-device: SET only.
pub const ALL_SUB_DEVICES: u16 = 0xFFFF;

/// What a message asks, or answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandClass {
    /// `DISCOVERY_COMMAND`.
    Discovery,
    /// `DISCOVERY_COMMAND_RESPONSE`.
    DiscoveryResponse,
    /// `GET_COMMAND`.
    Get,
    /// `GET_COMMAND_RESPONSE`.
    GetResponse,
    /// `SET_COMMAND`.
    Set,
    /// `SET_COMMAND_RESPONSE`.
    SetResponse,
}

impl CommandClass {
    /// The byte on the wire.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Discovery => 0x10,
            Self::DiscoveryResponse => 0x11,
            Self::Get => 0x20,
            Self::GetResponse => 0x21,
            Self::Set => 0x30,
            Self::SetResponse => 0x31,
        }
    }

    /// From the byte on the wire.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0x10 => Self::Discovery,
            0x11 => Self::DiscoveryResponse,
            0x20 => Self::Get,
            0x21 => Self::GetResponse,
            0x30 => Self::Set,
            0x31 => Self::SetResponse,
            _ => return None,
        })
    }

    /// Whether this is a response.
    #[must_use]
    pub const fn is_response(self) -> bool {
        self.code() & 1 == 1
    }

    /// The class that answers this one.
    #[must_use]
    pub const fn response(self) -> Self {
        match self {
            Self::Discovery | Self::DiscoveryResponse => Self::DiscoveryResponse,
            Self::Get | Self::GetResponse => Self::GetResponse,
            Self::Set | Self::SetResponse => Self::SetResponse,
        }
    }
}

/// How a responder answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseType {
    /// Done; the data is the answer.
    Ack,
    /// Not ready: ask again after the time in the data, in tenths of a second.
    AckTimer,
    /// Refused; the data is the reason.
    Nack,
    /// More data than one message holds: ask again for the rest.
    AckOverflow,
}

impl ResponseType {
    /// The byte on the wire.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Ack => 0,
            Self::AckTimer => 1,
            Self::Nack => 2,
            Self::AckOverflow => 3,
        }
    }

    /// From the byte on the wire.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Ack,
            1 => Self::AckTimer,
            2 => Self::Nack,
            3 => Self::AckOverflow,
            _ => return None,
        })
    }
}

/// Why a responder refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NackReason {
    /// `NR_UNKNOWN_PID`.
    UnknownPid,
    /// `NR_FORMAT_ERROR`.
    FormatError,
    /// `NR_HARDWARE_FAULT`.
    HardwareFault,
    /// `NR_PROXY_REJECT`.
    ProxyReject,
    /// `NR_WRITE_PROTECT`.
    WriteProtect,
    /// `NR_UNSUPPORTED_COMMAND_CLASS`.
    UnsupportedCommandClass,
    /// `NR_DATA_OUT_OF_RANGE`.
    DataOutOfRange,
    /// `NR_BUFFER_FULL`.
    BufferFull,
    /// `NR_PACKET_SIZE_UNSUPPORTED`.
    PacketSizeUnsupported,
    /// `NR_SUB_DEVICE_OUT_OF_RANGE`.
    SubDeviceOutOfRange,
    /// `NR_PROXY_BUFFER_FULL`.
    ProxyBufferFull,
    /// A reason this does not know.
    Other(u16),
}

impl NackReason {
    const KNOWN: [Self; 11] = [
        Self::UnknownPid,
        Self::FormatError,
        Self::HardwareFault,
        Self::ProxyReject,
        Self::WriteProtect,
        Self::UnsupportedCommandClass,
        Self::DataOutOfRange,
        Self::BufferFull,
        Self::PacketSizeUnsupported,
        Self::SubDeviceOutOfRange,
        Self::ProxyBufferFull,
    ];

    /// The code on the wire.
    #[must_use]
    pub fn code(self) -> u16 {
        match self {
            Self::Other(c) => c,
            known => Self::KNOWN
                .iter()
                .position(|k| *k == known)
                .and_then(|i| u16::try_from(i).ok())
                .unwrap_or(u16::MAX),
        }
    }

    /// From the code on the wire.
    #[must_use]
    pub fn from_code(code: u16) -> Self {
        Self::KNOWN
            .get(usize::from(code))
            .copied()
            .unwrap_or(Self::Other(code))
    }
}

/// One RDM message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    /// To.
    pub destination: RdmUid,
    /// From.
    pub source: RdmUid,
    /// The transaction number: a response carries its request's.
    pub transaction: u8,
    /// The port ID in a request, from 1; the response type in a response.
    pub port: u8,
    /// Messages the responder has queued (in a response).
    pub message_count: u8,
    /// Zero for the root device.
    pub sub_device: u16,
    /// Get, set, discovery, or a response to one.
    pub command_class: CommandClass,
    /// The parameter.
    pub pid: u16,
    /// Parameter data; more than [`MAX_PDL`] bytes is cut when encoding.
    pub data: Vec<u8>,
}

impl Packet {
    /// A request to the root device, from port 1.
    #[must_use]
    pub fn request(
        command_class: CommandClass,
        destination: RdmUid,
        pid: u16,
        data: Vec<u8>,
    ) -> Self {
        Self {
            destination,
            source: RdmUid::MIN,
            transaction: 0,
            port: 1,
            message_count: 0,
            sub_device: ROOT,
            command_class,
            pid,
            data,
        }
    }

    /// The response to this request.
    #[must_use]
    pub fn reply(&self, from: RdmUid, response: ResponseType, data: Vec<u8>) -> Self {
        Self {
            destination: self.source,
            source: from,
            transaction: self.transaction,
            port: response.code(),
            message_count: 0,
            sub_device: self.sub_device,
            command_class: self.command_class.response(),
            pid: self.pid,
            data,
        }
    }

    /// A refusal of this request.
    #[must_use]
    pub fn nack(&self, from: RdmUid, reason: NackReason) -> Self {
        self.reply(
            from,
            ResponseType::Nack,
            reason.code().to_be_bytes().to_vec(),
        )
    }

    /// How a response answered; `None` for a request.
    #[must_use]
    pub fn response_type(&self) -> Option<ResponseType> {
        if self.command_class.is_response() {
            ResponseType::from_code(self.port)
        } else {
            None
        }
    }

    /// Why a NACK refused.
    #[must_use]
    pub fn nack_reason(&self) -> Option<NackReason> {
        match (self.response_type(), self.data.as_slice()) {
            (Some(ResponseType::Nack), &[hi, lo, ..]) => {
                Some(NackReason::from_code(u16::from_be_bytes([hi, lo])))
            }
            _ => None,
        }
    }

    /// The bytes on the wire, from the start code to the checksum.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let data = self.data.get(..MAX_PDL).unwrap_or(&self.data);
        let pdl = u8::try_from(data.len()).unwrap_or(0);
        let mut b = Vec::with_capacity(HEADER_LEN + data.len() + 2);
        b.extend_from_slice(&[START_CODE, SUB_START_CODE, pdl.saturating_add(24)]);
        b.extend_from_slice(&self.destination.to_bytes());
        b.extend_from_slice(&self.source.to_bytes());
        b.extend_from_slice(&[self.transaction, self.port, self.message_count]);
        b.extend_from_slice(&self.sub_device.to_be_bytes());
        b.push(self.command_class.code());
        b.extend_from_slice(&self.pid.to_be_bytes());
        b.push(pdl);
        b.extend_from_slice(data);
        let sum = checksum(&b);
        b.extend_from_slice(&sum.to_be_bytes());
        b
    }

    /// Read a message. The checksum is verified before anything is trusted.
    ///
    /// # Errors
    /// [`RdmError`].
    pub fn decode(b: &[u8]) -> Result<Self, RdmError> {
        let &[start, sub_start, len, ..] = b else {
            return Err(RdmError::Short);
        };
        if start != START_CODE || sub_start != SUB_START_CODE {
            return Err(RdmError::NotRdm);
        }
        let n = usize::from(len);
        if n < HEADER_LEN {
            return Err(RdmError::Length(len));
        }
        let body = b.get(..n).ok_or(RdmError::Short)?;
        let found = match b.get(n..n + 2) {
            Some(&[hi, lo]) => u16::from_be_bytes([hi, lo]),
            _ => return Err(RdmError::Short),
        };
        let expected = checksum(body);
        if expected != found {
            return Err(RdmError::Checksum { expected, found });
        }
        let field = |i: usize| body.get(i).copied().ok_or(RdmError::Short);
        let pdl = field(23)?;
        if HEADER_LEN + usize::from(pdl) != n {
            return Err(RdmError::Length(len));
        }
        let class = field(20)?;
        Ok(Self {
            destination: body
                .get(3..)
                .and_then(RdmUid::read)
                .ok_or(RdmError::Short)?,
            source: body
                .get(9..)
                .and_then(RdmUid::read)
                .ok_or(RdmError::Short)?,
            transaction: field(15)?,
            port: field(16)?,
            message_count: field(17)?,
            sub_device: u16::from_be_bytes([field(18)?, field(19)?]),
            command_class: CommandClass::from_code(class).ok_or(RdmError::CommandClass(class))?,
            pid: u16::from_be_bytes([field(21)?, field(22)?]),
            data: body.get(HEADER_LEN..).unwrap_or(&[]).to_vec(),
        })
    }
}

/// The 16-bit additive checksum.
#[must_use]
pub fn checksum(bytes: &[u8]) -> u16 {
    bytes
        .iter()
        .fold(0_u16, |sum, &b| sum.wrapping_add(u16::from(b)))
}

/// Why a message could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdmError {
    /// Not an E1.20 message: another start code or sub-start code.
    NotRdm,
    /// Shorter than its length says.
    Short,
    /// A message length that disagrees with the header or the data length.
    Length(u8),
    /// The checksum is wrong: a collision, or noise.
    Checksum {
        /// Computed.
        expected: u16,
        /// Received.
        found: u16,
    },
    /// An unknown command class.
    CommandClass(u8),
}
