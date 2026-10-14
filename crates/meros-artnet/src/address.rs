// SPDX-License-Identifier: AGPL-3.0-only
//! Port-Addresses (Art-Net 4): fifteen bits — a Net of seven, a Sub-Net of
//! four, and a Universe of four.
//!
//! Paperwork uses both forms — "Net 1, Sub-Net 2, Universe 3" and "port 291"
//! — so both are here, and [`PortAddress`]'s display gives both.

use std::fmt;

/// A 15-bit Art-Net Port-Address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PortAddress(u16);

impl PortAddress {
    /// The highest Port-Address.
    pub const MAX: u16 = 0x7FFF;

    /// From the combined number; `None` above 32 767.
    #[must_use]
    pub const fn new(address: u16) -> Option<Self> {
        if address > Self::MAX {
            None
        } else {
            Some(Self(address))
        }
    }

    /// From its parts; `None` if any is out of range (net 0–127, sub-net and
    /// universe 0–15).
    #[must_use]
    pub const fn from_parts(net: u8, subnet: u8, universe: u8) -> Option<Self> {
        if net > 0x7F || subnet > 0xF || universe > 0xF {
            return None;
        }
        Some(Self(
            ((net as u16) << 8) | ((subnet as u16) << 4) | universe as u16,
        ))
    }

    /// The combined number.
    #[must_use]
    pub const fn get(self) -> u16 {
        self.0
    }

    /// The Net: bits 14–8.
    #[must_use]
    pub const fn net(self) -> u8 {
        (self.0 >> 8) as u8
    }

    /// The Sub-Net: bits 7–4.
    #[must_use]
    pub const fn subnet(self) -> u8 {
        ((self.0 >> 4) & 0xF) as u8
    }

    /// The Universe: bits 3–0.
    #[must_use]
    pub const fn universe(self) -> u8 {
        (self.0 & 0xF) as u8
    }

    /// The low byte, `SubUni` on the wire: sub-net and universe.
    #[must_use]
    pub const fn sub_uni(self) -> u8 {
        (self.0 & 0xFF) as u8
    }
}

impl fmt::Display for PortAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{} ({})",
            self.net(),
            self.subnet(),
            self.universe(),
            self.0
        )
    }
}
