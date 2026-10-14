// SPDX-License-Identifier: AGPL-3.0-only
//! RDM UIDs: a 16-bit ESTA manufacturer ID and a 32-bit device number, 48 bits
//! on the wire, most significant byte first.

use std::fmt;

/// A device's unique ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RdmUid {
    /// The ESTA manufacturer ID.
    pub manufacturer: u16,
    /// The manufacturer's device number.
    pub device: u32,
}

impl RdmUid {
    /// Every device: the broadcast address.
    pub const ALL: Self = Self::new(0xFFFF, 0xFFFF_FFFF);
    /// The lowest UID: the bottom of the discovery range.
    pub const MIN: Self = Self::new(0, 0);

    /// A UID.
    #[must_use]
    pub const fn new(manufacturer: u16, device: u32) -> Self {
        Self {
            manufacturer,
            device,
        }
    }

    /// Every device of one manufacturer.
    #[must_use]
    pub const fn all_of(manufacturer: u16) -> Self {
        Self::new(manufacturer, 0xFFFF_FFFF)
    }

    /// Whether this addresses more than one device. No responder answers a
    /// broadcast, except to discovery.
    #[must_use]
    pub const fn is_broadcast(self) -> bool {
        self.device == 0xFFFF_FFFF
    }

    /// Whether a packet sent to `self` reaches `device`.
    #[must_use]
    pub const fn reaches(self, device: Self) -> bool {
        (self.manufacturer == 0xFFFF || self.manufacturer == device.manufacturer)
            && (self.device == 0xFFFF_FFFF || self.device == device.device)
    }

    /// As a 48-bit number, for arithmetic on discovery ranges.
    #[must_use]
    pub fn to_u64(self) -> u64 {
        (u64::from(self.manufacturer) << 32) | u64::from(self.device)
    }

    /// From a 48-bit number; higher bits are ignored.
    #[must_use]
    pub fn from_u64(v: u64) -> Self {
        let [_, _, m0, m1, d0, d1, d2, d3] = v.to_be_bytes();
        Self::new(
            u16::from_be_bytes([m0, m1]),
            u32::from_be_bytes([d0, d1, d2, d3]),
        )
    }

    /// The six bytes on the wire.
    #[must_use]
    pub fn to_bytes(self) -> [u8; 6] {
        let [m0, m1] = self.manufacturer.to_be_bytes();
        let [d0, d1, d2, d3] = self.device.to_be_bytes();
        [m0, m1, d0, d1, d2, d3]
    }

    /// From the six bytes on the wire.
    #[must_use]
    pub fn from_bytes([m0, m1, d0, d1, d2, d3]: [u8; 6]) -> Self {
        Self::new(
            u16::from_be_bytes([m0, m1]),
            u32::from_be_bytes([d0, d1, d2, d3]),
        )
    }

    /// The first six bytes of `b`, if there are six.
    #[must_use]
    pub fn read(b: &[u8]) -> Option<Self> {
        b.get(..6)
            .and_then(|s| <[u8; 6]>::try_from(s).ok())
            .map(Self::from_bytes)
    }
}

impl fmt::Display for RdmUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04X}:{:08X}", self.manufacturer, self.device)
    }
}
