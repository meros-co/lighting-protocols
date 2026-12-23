// SPDX-License-Identifier: MIT
//! The header every Art-Net packet shares, and reading it back.

use crate::{ID, PROTOCOL_VERSION, PacketError};

/// The twelve-byte header: ID, opcode (little-endian), version (big-endian).
#[must_use]
pub fn header(op: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(530);
    b.extend_from_slice(&ID);
    b.extend_from_slice(&op.to_le_bytes());
    b.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    b
}

/// A packet's opcode, if it is Art-Net at all.
///
/// # Errors
/// [`PacketError::NotArtNet`].
pub fn opcode(b: &[u8]) -> Result<u16, PacketError> {
    match b {
        [i0, i1, i2, i3, i4, i5, i6, i7, lo, hi, ..]
            if [*i0, *i1, *i2, *i3, *i4, *i5, *i6, *i7] == ID =>
        {
            Ok(u16::from_le_bytes([*lo, *hi]))
        }
        _ => Err(PacketError::NotArtNet),
    }
}

/// Check the ID, opcode and version of a packet that carries a version.
///
/// # Errors
/// [`PacketError`] saying what was wrong.
pub fn check(b: &[u8], op: u16) -> Result<(), PacketError> {
    let found = opcode(b)?;
    if found != op {
        return Err(PacketError::OtherOpcode(found));
    }
    let version = match b.get(10..12) {
        Some(&[hi, lo]) => u16::from_be_bytes([hi, lo]),
        _ => return Err(PacketError::NotArtNet),
    };
    if version < PROTOCOL_VERSION {
        return Err(PacketError::OldVersion(version));
    }
    Ok(())
}

/// A byte, or the packet is too short.
///
/// # Errors
/// [`PacketError::Invalid`].
pub fn byte(b: &[u8], at: usize) -> Result<u8, PacketError> {
    b.get(at).copied().ok_or(PacketError::Invalid)
}

/// A fixed-width, NUL-padded text field; always leaves room for the NUL, and
/// never cuts a character in half.
pub fn put_text(out: &mut Vec<u8>, text: &str, width: usize) {
    let mut end = text.len().min(width.saturating_sub(1));
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let start = out.len();
    out.extend_from_slice(text.as_bytes().get(..end).unwrap_or(&[]));
    out.resize(start + width, 0);
}

/// A fixed-width text field back, up to its first NUL and without the spaces
/// some nodes pad it with.
#[must_use]
pub fn text(b: &[u8], at: usize, width: usize) -> String {
    let field = b.get(at..at + width).unwrap_or(&[]);
    let end = field.iter().position(|c| *c == 0).unwrap_or(field.len());
    String::from_utf8_lossy(field.get(..end).unwrap_or(&[]))
        .trim_end()
        .to_owned()
}
