// SPDX-License-Identifier: AGPL-3.0-only
//! `ArtTrigger`: a remote trigger — a key press, a macro, a show — which a
//! controller routes to its trigger system.

use crate::PacketError;
use crate::wire::{byte, check, header};

/// `ArtTrigger`.
pub const OP_TRIGGER: u16 = 0x9900;

/// The OEM code meaning "for everyone": the key is one of the defined kinds.
pub const OEM_GENERAL: u16 = 0xFFFF;

/// What a general trigger means (Art-Net 4, `Key` for OEM `0xFFFF`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKey {
    /// `SubKey` is an ASCII key press.
    Ascii,
    /// `SubKey` is a macro number.
    Macro,
    /// `SubKey` is a soft key.
    Soft,
    /// `SubKey` is a show number.
    Show,
    /// Anything else, or any key for a specific OEM.
    Other(u8),
}

/// `ArtTrigger`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtTrigger {
    /// Who the trigger is for: [`OEM_GENERAL`], or one manufacturer's code.
    pub oem: u16,
    /// The key.
    pub key: u8,
    /// The sub-key.
    pub sub_key: u8,
    /// Payload, up to 512 bytes.
    pub data: Vec<u8>,
}

impl ArtTrigger {
    /// Encode: always 530 bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = header(OP_TRIGGER);
        b.extend_from_slice(&[0, 0]);
        b.extend_from_slice(&self.oem.to_be_bytes());
        b.push(self.key);
        b.push(self.sub_key);
        let start = b.len();
        b.extend_from_slice(self.data.get(..512).unwrap_or(&self.data));
        b.resize(start + 512, 0);
        b
    }

    /// Decode.
    ///
    /// # Errors
    /// [`PacketError`].
    pub fn decode(b: &[u8]) -> Result<Self, PacketError> {
        check(b, OP_TRIGGER)?;
        Ok(Self {
            oem: u16::from_be_bytes([byte(b, 14)?, byte(b, 15)?]),
            key: byte(b, 16)?,
            sub_key: byte(b, 17)?,
            data: b.get(18..).unwrap_or(&[]).to_vec(),
        })
    }

    /// What a general trigger's key means.
    #[must_use]
    pub fn meaning(&self) -> TriggerKey {
        match (self.oem, self.key) {
            (OEM_GENERAL, 0) => TriggerKey::Ascii,
            (OEM_GENERAL, 1) => TriggerKey::Macro,
            (OEM_GENERAL, 2) => TriggerKey::Soft,
            (OEM_GENERAL, 3) => TriggerKey::Show,
            (_, k) => TriggerKey::Other(k),
        }
    }
}
