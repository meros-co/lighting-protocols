// SPDX-License-Identifier: MIT
//! RDM over Art-Net: the table of devices behind each port (`ArtTodRequest`,
//! `ArtTodData`, `ArtTodControl`), and RDM messages themselves (`ArtRdm`).
//!
//! The parts the field gets wrong:
//!
//! * **A port's table spans several packets.** A node has room for 200 UIDs
//!   in one `ArtTodData`; a bigger table goes in blocks, numbered from 0,
//!   each saying how many UIDs the whole table holds. [`TodAssembler`] puts
//!   them back together and says when it has them all.
//! * **The address is split.** These packets carry the Net on its own and
//!   only the low byte of the Port-Address (Sub-Net and Universe), so a
//!   [`PortAddress`] is rebuilt from both.
//! * **`ArtRdm` carries the RDM message without its start code.** The
//!   `0xCC` is implied, and the rest of the packet is the message.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use crate::PacketError;
use crate::address::PortAddress;
use crate::wire::{byte, check, header};

/// `ArtTodRequest`.
pub const OP_TOD_REQUEST: u16 = 0x8000;
/// `ArtTodData`.
pub const OP_TOD_DATA: u16 = 0x8100;
/// `ArtTodControl`.
pub const OP_TOD_CONTROL: u16 = 0x8200;
/// `ArtRdm`.
pub const OP_RDM: u16 = 0x8300;

/// The RDM version these packets carry: ANSI E1.20.
pub const RDM_VERSION: u8 = 0x01;
/// The version a gateway built to the draft of E1.20 carries: read, not sent.
pub const RDM_VERSION_DRAFT: u8 = 0x00;
/// The most Port-Addresses one `ArtTodRequest` asks about.
pub const MAX_REQUEST_ADDRESSES: usize = 32;
/// The most UIDs one `ArtTodData` carries.
pub const MAX_UIDS_PER_PACKET: usize = 200;
/// The most bytes of RDM message one `ArtRdm` carries: a whole E1.20
/// message, less its start code.
pub const MAX_RDM_LEN: usize = 256;

/// An RDM UID: the ESTA manufacturer ID, then the device ID, big-endian.
pub type Uid = [u8; 6];

/// The four bytes after the version that these packets leave spare, then
/// the Net, the command, and the low byte of a Port-Address.
fn addressed(op: u16, first: u8, net: u8, command: u8, address: u8) -> Vec<u8> {
    let mut b = header(op);
    b.push(first);
    b.push(0); // Filler
    b.extend_from_slice(&[0; 7]); // Spare
    b.push(net);
    b.push(command);
    b.push(address);
    b
}

/// A Port-Address from a packet's Net and its low byte.
fn port_address(net: u8, low: u8) -> Result<PortAddress, PacketError> {
    PortAddress::new(u16::from(net & 0x7F) << 8 | u16::from(low)).ok_or(PacketError::Invalid)
}

/// `ArtTodRequest`: a controller asks the nodes for the devices behind some
/// ports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtTodRequest {
    /// The Net every address shares.
    pub net: u8,
    /// The ports asked about: the low byte of each Port-Address, up to
    /// [`MAX_REQUEST_ADDRESSES`].
    pub addresses: Vec<u8>,
}

impl ArtTodRequest {
    /// Ask about these ports, which must share a Net; `None` if they do not,
    /// or are more than one packet holds.
    #[must_use]
    pub fn for_ports(ports: &[PortAddress]) -> Option<Self> {
        let net = ports.first()?.net();
        if ports.len() > MAX_REQUEST_ADDRESSES || ports.iter().any(|p| p.net() != net) {
            return None;
        }
        Some(Self {
            net,
            addresses: ports.iter().map(|p| p.sub_uni()).collect(),
        })
    }

    /// The Port-Addresses asked about.
    ///
    /// # Errors
    /// [`PacketError::Invalid`] if the Net is out of range.
    pub fn ports(&self) -> Result<Vec<PortAddress>, PacketError> {
        self.addresses
            .iter()
            .map(|a| port_address(self.net, *a))
            .collect()
    }

    /// Encode: always 56 bytes, since the packet's address field has room for
    /// [`MAX_REQUEST_ADDRESSES`] however many are asked about; the rest is
    /// zeros. Addresses beyond that are left out.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let addresses = self
            .addresses
            .get(..MAX_REQUEST_ADDRESSES)
            .unwrap_or(&self.addresses);
        let count = u8::try_from(addresses.len()).unwrap_or(0);
        // The command is TodFull, the only one there is.
        let mut b = addressed(OP_TOD_REQUEST, 0, self.net, 0x00, count);
        b.extend_from_slice(addresses);
        b.resize(24 + MAX_REQUEST_ADDRESSES, 0);
        b
    }

    /// Decode, with or without the padding.
    ///
    /// # Errors
    /// [`PacketError`].
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        check(b, OP_TOD_REQUEST)?;
        let count = usize::from(byte(b, 23)?);
        if count > MAX_REQUEST_ADDRESSES {
            return Err(PacketError::Invalid);
        }
        let addresses = b.get(24..24 + count).ok_or(PacketError::Invalid)?;
        Ok(Self {
            net: byte(b, 21)? & 0x7F,
            addresses: addresses.to_vec(),
        })
    }
}

/// Whether an `ArtTodData` is the table, or the node saying it cannot give
/// one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodResponse {
    /// The table, or a block of it.
    Full,
    /// The node's table is not available (`TodNak`).
    Nak,
}

/// `ArtTodData`: the devices behind one port, or one block of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtTodData {
    /// The node's physical port, 1 to 4.
    pub port: u8,
    /// Which logical port of the node, as in its `ArtPollReply`.
    pub bind_index: u8,
    /// The Port-Address the table is for.
    pub address: PortAddress,
    /// The table, or a refusal.
    pub response: TodResponse,
    /// How many UIDs the whole table holds, across every block.
    pub uid_total: u16,
    /// Which block this is, from 0.
    pub block: u8,
    /// This block's UIDs, up to [`MAX_UIDS_PER_PACKET`].
    pub uids: Vec<Uid>,
}

impl ArtTodData {
    /// The packets that carry a whole table: as many blocks as it takes.
    #[must_use]
    pub fn blocks(port: u8, bind_index: u8, address: PortAddress, uids: &[Uid]) -> Vec<Self> {
        let total = u16::try_from(uids.len()).unwrap_or(u16::MAX);
        let mut chunks: Vec<&[Uid]> = uids.chunks(MAX_UIDS_PER_PACKET).collect();
        if chunks.is_empty() {
            // An empty table is still an answer.
            chunks.push(&[]);
        }
        chunks
            .into_iter()
            .zip(0..=u8::MAX)
            .map(|(chunk, block)| Self {
                port,
                bind_index,
                address,
                response: TodResponse::Full,
                uid_total: total,
                block,
                uids: chunk.to_vec(),
            })
            .collect()
    }

    /// Encode. UIDs beyond [`MAX_UIDS_PER_PACKET`] are left out.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let uids = self.uids.get(..MAX_UIDS_PER_PACKET).unwrap_or(&self.uids);
        let mut b = header(OP_TOD_DATA);
        b.push(RDM_VERSION);
        b.push(self.port);
        b.extend_from_slice(&[0; 6]); // Spare
        b.push(self.bind_index);
        b.push(self.address.net());
        b.push(match self.response {
            TodResponse::Full => 0x00,
            TodResponse::Nak => 0xFF,
        });
        b.push(self.address.sub_uni());
        b.extend_from_slice(&self.uid_total.to_be_bytes());
        b.push(self.block);
        b.push(u8::try_from(uids.len()).unwrap_or(0));
        for uid in uids {
            b.extend_from_slice(uid);
        }
        b
    }

    /// Decode.
    ///
    /// # Errors
    /// [`PacketError`].
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        check(b, OP_TOD_DATA)?;
        let response = match byte(b, 22)? {
            0x00 => TodResponse::Full,
            0xFF => TodResponse::Nak,
            _ => return Err(PacketError::Invalid),
        };
        let count = usize::from(byte(b, 27)?);
        if count > MAX_UIDS_PER_PACKET {
            return Err(PacketError::Invalid);
        }
        let table = b.get(28..28 + count * 6).ok_or(PacketError::Invalid)?;
        let uids = table.as_chunks::<6>().0.to_vec();
        Ok(Self {
            port: byte(b, 13)?,
            bind_index: byte(b, 20)?,
            address: port_address(byte(b, 21)?, byte(b, 23)?)?,
            response,
            uid_total: u16::from_be_bytes([byte(b, 24)?, byte(b, 25)?]),
            block: byte(b, 26)?,
            uids,
        })
    }
}

/// What a controller has heard of one port's table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Partial {
    total: u16,
    blocks: BTreeMap<u8, Vec<Uid>>,
}

/// Puts each port's table back together from its blocks.
///
/// Keyed by the node and its logical port, since two nodes may both answer
/// for one Port-Address. A block whose total differs from the ones before it
/// starts the table again: the node's table changed under it.
#[derive(Clone, Debug, Default)]
pub struct TodAssembler {
    tables: BTreeMap<(Ipv4Addr, u8, PortAddress), Partial>,
}

impl TodAssembler {
    /// Take in a block from the node at `node`. Returns the whole table once every UID it promised has
    /// arrived, and forgets it; `None` until then, or for a `TodNak`.
    pub fn heard(&mut self, node: Ipv4Addr, data: &ArtTodData) -> Option<Vec<Uid>> {
        let key = (node, data.bind_index, data.address);
        if data.response == TodResponse::Nak {
            self.tables.remove(&key);
            return None;
        }
        let partial = self.tables.entry(key).or_default();
        if partial.total != data.uid_total {
            *partial = Partial {
                total: data.uid_total,
                blocks: BTreeMap::new(),
            };
        }
        partial.blocks.insert(data.block, data.uids.clone());
        let held: usize = partial.blocks.values().map(Vec::len).sum();
        if held < usize::from(partial.total) {
            return None;
        }
        let table = self.tables.remove(&key)?;
        Some(table.blocks.into_values().flatten().collect())
    }
}

/// What an `ArtTodControl` asks a node to do with a port's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodCommand {
    /// Nothing.
    None,
    /// Forget the table and discover the port again.
    Flush,
    /// Stop discovering this port.
    End,
    /// Turn incremental discovery on.
    IncrementalOn,
    /// Turn incremental discovery off.
    IncrementalOff,
}

impl TodCommand {
    fn code(self) -> u8 {
        match self {
            Self::None => 0x00,
            Self::Flush => 0x01,
            Self::End => 0x02,
            Self::IncrementalOn => 0x03,
            Self::IncrementalOff => 0x04,
        }
    }

    fn of(code: u8) -> Option<Self> {
        Some(match code {
            0x00 => Self::None,
            0x01 => Self::Flush,
            0x02 => Self::End,
            0x03 => Self::IncrementalOn,
            0x04 => Self::IncrementalOff,
            _ => return None,
        })
    }
}

/// `ArtTodControl`: tell a node what to do with one port's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtTodControl {
    /// The port.
    pub address: PortAddress,
    /// What to do.
    pub command: TodCommand,
}

impl ArtTodControl {
    /// The packet's length on the wire.
    pub const LEN: usize = 24;

    /// Encode.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        addressed(
            OP_TOD_CONTROL,
            0,
            self.address.net(),
            self.command.code(),
            self.address.sub_uni(),
        )
    }

    /// Decode.
    ///
    /// # Errors
    /// [`PacketError`].
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        check(b, OP_TOD_CONTROL)?;
        Ok(Self {
            address: port_address(byte(b, 21)?, byte(b, 23)?)?,
            command: TodCommand::of(byte(b, 22)?).ok_or(PacketError::Invalid)?,
        })
    }
}

/// `ArtRdm`: an RDM message to or from the devices behind one port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtRdm {
    /// The port.
    pub address: PortAddress,
    /// The RDM message, from its sub-start code: the `0xCC` start code is
    /// implied. Up to [`MAX_RDM_LEN`] bytes.
    pub message: Vec<u8>,
}

impl ArtRdm {
    /// Encode. A message longer than [`MAX_RDM_LEN`] is cut there.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let message = self.message.get(..MAX_RDM_LEN).unwrap_or(&self.message);
        // The command is ArProcess, the only one there is.
        let mut b = addressed(
            OP_RDM,
            RDM_VERSION,
            self.address.net(),
            0x00,
            self.address.sub_uni(),
        );
        b.extend_from_slice(message);
        b
    }

    /// Decode.
    ///
    /// # Errors
    /// [`PacketError`]: also when the RDM version is neither E1.20's nor its
    /// draft's, or there is no message.
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        check(b, OP_RDM)?;
        let version = byte(b, 12)?;
        if !matches!(version, RDM_VERSION | RDM_VERSION_DRAFT) || byte(b, 22)? != 0x00 {
            return Err(PacketError::Invalid);
        }
        let message = b.get(24..).unwrap_or(&[]);
        if message.is_empty() || message.len() > MAX_RDM_LEN {
            return Err(PacketError::Invalid);
        }
        Ok(Self {
            address: port_address(byte(b, 21)?, byte(b, 23)?)?,
            message: message.to_vec(),
        })
    }
}
