// SPDX-License-Identifier: MIT
//! E1.31 packet construction and parsing.
//!
//! The wire format is three nested ACN PDUs. Byte offsets are given throughout
//! because the standard is specified that way and because an off-by-one here
//! produces a packet that some receivers accept and others silently drop, which
//! is the worst kind of bug to chase from a venue.
//!
//! ```text
//! Root layer      0   preamble 0x0010, postamble 0x0000
//!                 4   "ASC-E1.17\0\0\0"
//!                16   flags|length, vector, CID
//! Framing layer  38   flags|length, vector, source name (64)
//!               108   priority, sync address, sequence, options, universe
//! DMP layer     115   flags|length, vector, address/data type
//!               119   first address, increment, value count
//!               125   start code, then slots
//! ```

use crate::error::{Result, SacnError};

/// Bytes before the DMX start code in a data packet.
pub const DATA_HEADER_LEN: usize = 126;

/// Largest data packet: header plus a full universe.
pub const MAX_DATA_PACKET: usize = DATA_HEADER_LEN + 512;

/// The ACN packet identifier, `"ASC-E1.17"` padded to twelve bytes.
pub const ACN_PID: [u8; 12] = [
    0x41, 0x53, 0x43, 0x2d, 0x45, 0x31, 0x2e, 0x31, 0x37, 0x00, 0x00, 0x00,
];

/// Root vector for a DMX data packet.
pub const VECTOR_ROOT_DATA: u32 = 0x0000_0004;
/// Root vector for sync and discovery packets.
pub const VECTOR_ROOT_EXTENDED: u32 = 0x0000_0008;
/// Framing vector for a data packet.
pub const VECTOR_DATA_PACKET: u32 = 0x0000_0002;
/// Framing vector for a synchronization packet.
pub const VECTOR_EXT_SYNC: u32 = 0x0000_0001;
/// Framing vector for a discovery packet.
pub const VECTOR_EXT_DISCOVERY: u32 = 0x0000_0002;
/// Discovery layer vector.
pub const VECTOR_DISCOVERY_LIST: u32 = 0x0000_0001;
/// DMP vector: set property.
pub const VECTOR_DMP_SET_PROPERTY: u8 = 0x02;

/// Default per-packet priority (E1.31 §6.2.3).
pub const DEFAULT_PRIORITY: u8 = 100;
/// Highest legal priority.
pub const MAX_PRIORITY: u8 = 200;

/// Options bit: this data is for preview only and must not drive a live rig.
pub const OPT_PREVIEW: u8 = 0b1000_0000;
/// Options bit: the source has terminated this stream.
pub const OPT_TERMINATED: u8 = 0b0100_0000;
/// Options bit: force synchronization even without sync packets.
pub const OPT_FORCE_SYNC: u8 = 0b0010_0000;

/// A component identifier — a UUID, stable per installation.
///
/// Stability matters: receivers key their source tracking on the CID, so a
/// console that generates a fresh one each launch appears as a new source every
/// time and its old streams linger until they time out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Cid(pub [u8; 16]);

impl Cid {
    /// Wrap raw bytes.
    #[must_use]
    pub const fn from_bytes(b: [u8; 16]) -> Self {
        Self(b)
    }

    /// Render in the canonical UUID form.
    #[must_use]
    pub fn to_hyphenated(self) -> String {
        use core::fmt::Write as _;
        let mut out = String::with_capacity(36);
        for (i, b) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                out.push('-');
            }
            let _ = write!(out, "{b:02x}");
        }
        out
    }
}

/// A parsed or constructed E1.31 data packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataPacket {
    /// Sender identity.
    pub cid: Cid,
    /// Human-readable source name, up to 63 bytes plus a terminator.
    pub source_name: String,
    /// Per-packet priority, 0–200. Zero means "do not use".
    pub priority: u8,
    /// Sync universe, or zero for unsynchronized.
    pub sync_address: u16,
    /// Per-universe sequence number.
    pub sequence: u8,
    /// Option bits.
    pub options: u8,
    /// Universe number.
    pub universe: u16,
    /// DMX start code — `0x00` for dimmer data, `0xDD` for per-slot priority.
    pub start_code: u8,
    /// Slot values.
    pub slots: Vec<u8>,
}

impl DataPacket {
    /// A data packet with the usual defaults.
    #[must_use]
    pub fn new(cid: Cid, source_name: &str, universe: u16, slots: Vec<u8>) -> Self {
        Self {
            cid,
            source_name: source_name.to_owned(),
            priority: DEFAULT_PRIORITY,
            sync_address: 0,
            sequence: 0,
            options: 0,
            universe,
            start_code: 0x00,
            slots,
        }
    }

    /// Whether this packet is flagged preview-only.
    #[must_use]
    pub fn is_preview(&self) -> bool {
        self.options & OPT_PREVIEW != 0
    }

    /// Whether the source has terminated this stream.
    #[must_use]
    pub fn is_terminated(&self) -> bool {
        self.options & OPT_TERMINATED != 0
    }

    /// Whether this carries per-slot priority rather than levels.
    #[must_use]
    pub fn is_per_slot_priority(&self) -> bool {
        self.start_code == 0xDD
    }

    /// Encode onto the wire.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let n = self.slots.len().min(512);
        let total = DATA_HEADER_LEN + n;
        let mut b = Vec::with_capacity(total);

        // Root layer.
        b.extend_from_slice(&0x0010u16.to_be_bytes()); // preamble size
        b.extend_from_slice(&0x0000u16.to_be_bytes()); // post-amble size
        b.extend_from_slice(&ACN_PID);
        b.extend_from_slice(&pdu_flags(total - 16));
        b.extend_from_slice(&VECTOR_ROOT_DATA.to_be_bytes());
        b.extend_from_slice(&self.cid.0);

        // Framing layer.
        b.extend_from_slice(&pdu_flags(total - 38));
        b.extend_from_slice(&VECTOR_DATA_PACKET.to_be_bytes());
        b.extend_from_slice(&fixed_name(&self.source_name));
        b.push(self.priority.min(MAX_PRIORITY));
        b.extend_from_slice(&self.sync_address.to_be_bytes());
        b.push(self.sequence);
        b.push(self.options);
        b.extend_from_slice(&self.universe.to_be_bytes());

        // DMP layer.
        b.extend_from_slice(&pdu_flags(total - 115));
        b.push(VECTOR_DMP_SET_PROPERTY);
        b.push(0xa1); // address type and data type
        b.extend_from_slice(&0x0000u16.to_be_bytes()); // first property address
        b.extend_from_slice(&0x0001u16.to_be_bytes()); // address increment
        // Value count includes the start code.
        b.extend_from_slice(&u16::try_from(n + 1).unwrap_or(u16::MAX).to_be_bytes());
        b.push(self.start_code);
        b.extend_from_slice(self.slots.get(..n).unwrap_or(&[]));
        b
    }

    /// Decode from the wire.
    ///
    /// # Errors
    ///
    /// [`SacnError::Malformed`] with the field that failed, so a packet capture
    /// can be reasoned about rather than merely rejected.
    pub fn decode(b: &[u8]) -> Result<Self> {
        // The ACN identifier is checked **first** — before even the length: it
        // is the discriminator, and it separates "this datagram is not E1.31 at
        // all" from "this is E1.31 and something in it is wrong". On a shared
        // network the first case is ordinary traffic and the second is a bug
        // worth chasing, and a receiver that conflates them logs noise instead
        // of faults.
        if b.get(4..16) != Some(&ACN_PID[..]) {
            return Err(SacnError::NotE131);
        }
        if b.len() < DATA_HEADER_LEN {
            return Err(SacnError::Malformed {
                what: "packet",
                why: format!("{} bytes, need at least {DATA_HEADER_LEN}", b.len()),
            });
        }
        if be16(b, 0)? != 0x0010 {
            return Err(SacnError::Malformed {
                what: "preamble size",
                why: "expected 0x0010".to_owned(),
            });
        }
        let root_vector = be32(b, 18)?;
        if root_vector != VECTOR_ROOT_DATA {
            return Err(SacnError::Malformed {
                what: "root vector",
                why: format!("{root_vector:#010x} is not a data packet"),
            });
        }
        let framing_vector = be32(b, 40)?;
        if framing_vector != VECTOR_DATA_PACKET {
            return Err(SacnError::Malformed {
                what: "framing vector",
                why: format!("{framing_vector:#010x}"),
            });
        }

        if be16(b, 2)? != 0 {
            return Err(SacnError::Malformed {
                what: "post-amble size",
                why: "expected 0".to_owned(),
            });
        }
        // DMX is one run of one-byte properties from address zero; a DMP
        // layer that says anything else is not levels.
        if b.get(117..123) != Some(&[VECTOR_DMP_SET_PROPERTY, 0xa1, 0, 0, 0, 1]) {
            return Err(SacnError::Malformed {
                what: "DMP layer",
                why: "not the property range of DMX".to_owned(),
            });
        }

        let mut cid = [0u8; 16];
        cid.copy_from_slice(b.get(22..38).ok_or(SacnError::Truncated)?);

        let name_bytes = b.get(44..108).ok_or(SacnError::Truncated)?;
        let end = name_bytes.iter().position(|c| *c == 0).unwrap_or(64);
        let source_name =
            String::from_utf8_lossy(name_bytes.get(..end).unwrap_or(&[])).into_owned();

        let count = be16(b, 123)? as usize;
        // The count includes the start code, so a count of zero is malformed
        // rather than an empty universe.
        let slot_count = count.checked_sub(1).ok_or(SacnError::Malformed {
            what: "property value count",
            why: "zero; it must include the start code".to_owned(),
        })?;
        let available = b.len().saturating_sub(DATA_HEADER_LEN);
        let n = slot_count.min(available).min(512);

        Ok(Self {
            cid: Cid(cid),
            source_name,
            priority: *b.get(108).ok_or(SacnError::Truncated)?,
            sync_address: be16(b, 109)?,
            sequence: *b.get(111).ok_or(SacnError::Truncated)?,
            options: *b.get(112).ok_or(SacnError::Truncated)?,
            universe: be16(b, 113)?,
            start_code: *b.get(125).ok_or(SacnError::Truncated)?,
            slots: b
                .get(DATA_HEADER_LEN..DATA_HEADER_LEN + n)
                .unwrap_or(&[])
                .to_vec(),
        })
    }
}

/// A synchronization packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncPacket {
    /// Sender identity.
    pub cid: Cid,
    /// Sequence number, counted separately from data.
    pub sequence: u8,
    /// The universe whose data this releases.
    pub sync_address: u16,
}

impl SyncPacket {
    /// Encode onto the wire. A sync packet is always 49 bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        const TOTAL: usize = 49;
        let mut b = Vec::with_capacity(TOTAL);
        b.extend_from_slice(&0x0010u16.to_be_bytes());
        b.extend_from_slice(&0x0000u16.to_be_bytes());
        b.extend_from_slice(&ACN_PID);
        b.extend_from_slice(&pdu_flags(TOTAL - 16));
        b.extend_from_slice(&VECTOR_ROOT_EXTENDED.to_be_bytes());
        b.extend_from_slice(&self.cid.0);
        b.extend_from_slice(&pdu_flags(TOTAL - 38));
        b.extend_from_slice(&VECTOR_EXT_SYNC.to_be_bytes());
        b.push(self.sequence);
        b.extend_from_slice(&self.sync_address.to_be_bytes());
        b.extend_from_slice(&[0u8, 0u8]); // reserved
        b
    }

    /// Decode from the wire.
    ///
    /// # Errors
    ///
    /// [`SacnError::Malformed`] or [`SacnError::NotE131`].
    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() < 49 {
            return Err(SacnError::Truncated);
        }
        if b.get(4..16) != Some(&ACN_PID[..]) {
            return Err(SacnError::NotE131);
        }
        if be32(b, 40)? != VECTOR_EXT_SYNC {
            return Err(SacnError::Malformed {
                what: "framing vector",
                why: "not a synchronization packet".to_owned(),
            });
        }
        let mut cid = [0u8; 16];
        cid.copy_from_slice(b.get(22..38).ok_or(SacnError::Truncated)?);
        let sync_address = be16(b, 45)?;
        if sync_address == 0 {
            return Err(SacnError::Malformed {
                what: "sync address",
                why: "zero, which is no universe".to_owned(),
            });
        }
        Ok(Self {
            cid: Cid(cid),
            sequence: *b.get(44).ok_or(SacnError::Truncated)?,
            sync_address,
        })
    }
}

// ---------------------------------------------------------------------------
// Sequence numbers
// ---------------------------------------------------------------------------

/// How far back a sequence number goes before it is taken as a source that
/// restarted, not a straggler (E1.31 §6.7.2).
pub const SEQUENCE_WINDOW: i8 = -20;

/// Whether an incoming sequence number should be accepted.
///
/// **Normative, and the most common interop bug in the protocol.** The
/// comparison is `(int8)(incoming - last)`, in *wrapping* arithmetic — not a
/// plain integer compare. A naive `incoming > last` drops every packet for the
/// rest of the show the first time the counter wraps past 255, which happens
/// after about six seconds at 44 Hz.
///
/// A difference of zero is a duplicate, and one above [`SEQUENCE_WINDOW`] a
/// straggler: both are rejected. One of [`SEQUENCE_WINDOW`] or further back is
/// accepted, which lets a source resynchronize after a gap without waiting out
/// a timeout.
#[must_use]
pub fn sequence_accepted(incoming: u8, last: u8) -> bool {
    // The cast to `i8` is the whole point: it reinterprets the wrapped
    // difference as a signed distance, so 255 -> 0 reads as +1 rather than -255.
    #[allow(clippy::cast_possible_wrap)]
    let diff = incoming.wrapping_sub(last) as i8;

    // Two separate reasons to accept, kept separate because they mean different
    // things: one is the ordinary forward case, the other is a source that
    // restarted or was away long enough that resyncing beats waiting out a
    // timeout. Collapsing them into a single range test would hide that.
    let newer = diff > 0;
    let resynchronizing = diff <= SEQUENCE_WINDOW;
    newer || resynchronizing
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The ACN flags-and-length field: `0x7` in the top nibble, then a 12-bit length.
pub(crate) fn pdu_flags(length: usize) -> [u8; 2] {
    let l = u16::try_from(length).unwrap_or(0) & 0x0FFF;
    (0x7000 | l).to_be_bytes()
}

/// A source name padded to the 64-byte field, truncated on a character boundary.
///
/// Truncating mid-character would emit invalid UTF-8, which some receivers
/// display as replacement characters and others reject outright.
pub(crate) fn fixed_name(name: &str) -> [u8; 64] {
    let mut out = [0u8; 64];
    let mut end = name.len().min(63);
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(src) = name.as_bytes().get(..end)
        && let Some(dst) = out.get_mut(..end)
    {
        dst.copy_from_slice(src);
    }
    out
}

pub(crate) fn be16(b: &[u8], at: usize) -> Result<u16> {
    let s = b.get(at..at + 2).ok_or(SacnError::Truncated)?;
    Ok(u16::from_be_bytes([
        *s.first().ok_or(SacnError::Truncated)?,
        *s.get(1).ok_or(SacnError::Truncated)?,
    ]))
}

pub(crate) fn be32(b: &[u8], at: usize) -> Result<u32> {
    let s = b.get(at..at + 4).ok_or(SacnError::Truncated)?;
    let mut v = [0u8; 4];
    v.copy_from_slice(s);
    Ok(u32::from_be_bytes(v))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;

    fn cid() -> Cid {
        Cid::from_bytes([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef,
        ])
    }

    /// The byte layout is checked against the standard's own offsets, because a
    /// packet that some receivers accept and others drop is the worst thing to
    /// chase from a venue.
    #[test]
    fn a_full_universe_packet_matches_the_standard_layout() {
        let p = DataPacket::new(cid(), "Lights", 1, vec![255u8; 512]);
        let b = p.encode();
        assert_eq!(b.len(), 638, "a full-universe packet is 638 bytes");

        assert_eq!(&b[0..2], &[0x00, 0x10], "preamble size");
        assert_eq!(&b[2..4], &[0x00, 0x00], "post-amble size");
        assert_eq!(&b[4..16], &ACN_PID, "ACN packet identifier");
        assert_eq!(&b[16..18], &[0x72, 0x6e], "root flags|length = 0x726e");
        assert_eq!(&b[18..22], &[0, 0, 0, 4], "root vector");
        assert_eq!(&b[22..38], &cid().0, "CID");

        assert_eq!(&b[38..40], &[0x72, 0x58], "framing flags|length = 0x7258");
        assert_eq!(&b[40..44], &[0, 0, 0, 2], "framing vector");
        assert_eq!(&b[44..50], b"Lights", "source name");
        assert_eq!(b[107], 0, "the name field is zero-padded");
        assert_eq!(b[108], 100, "default priority");
        assert_eq!(&b[109..111], &[0, 0], "no sync universe");
        assert_eq!(b[111], 0, "sequence");
        assert_eq!(b[112], 0, "options");
        assert_eq!(&b[113..115], &[0, 1], "universe 1");

        assert_eq!(&b[115..117], &[0x72, 0x0b], "DMP flags|length = 0x720b");
        assert_eq!(b[117], 0x02, "DMP vector");
        assert_eq!(b[118], 0xa1, "address and data type");
        assert_eq!(&b[119..121], &[0, 0], "first property address");
        assert_eq!(&b[121..123], &[0, 1], "address increment");
        assert_eq!(
            &b[123..125],
            &[0x02, 0x01],
            "513 values, start code included"
        );
        assert_eq!(b[125], 0x00, "DMX start code");
        assert_eq!(b[126], 255, "first slot");
        assert_eq!(b[637], 255, "last slot");
    }

    #[test]
    fn packets_round_trip() {
        for slots in [vec![], vec![1u8], vec![7u8; 24], vec![9u8; 512]] {
            let mut p = DataPacket::new(cid(), "Console 1", 42, slots.clone());
            p.priority = 173;
            p.sequence = 200;
            p.sync_address = 7;
            p.options = OPT_PREVIEW;
            let back = DataPacket::decode(&p.encode()).expect("should decode");
            assert_eq!(back, p, "{} slots", slots.len());
            assert!(back.is_preview());
        }
    }

    #[test]
    fn a_partial_universe_declares_its_own_length() {
        let p = DataPacket::new(cid(), "x", 1, vec![5u8; 24]);
        let b = p.encode();
        assert_eq!(b.len(), DATA_HEADER_LEN + 24);
        assert_eq!(&b[123..125], &[0x00, 0x19], "25 values");
        let back = DataPacket::decode(&b).unwrap();
        assert_eq!(back.slots.len(), 24);
    }

    #[test]
    fn priority_is_capped_at_the_legal_maximum() {
        let mut p = DataPacket::new(cid(), "x", 1, vec![0; 4]);
        p.priority = 255;
        assert_eq!(p.encode()[108], MAX_PRIORITY);
    }

    /// E1.31 §6.2.3: priority zero means "do not use". It must survive the round
    /// trip so a receiver can act on it.
    #[test]
    fn priority_zero_survives() {
        let mut p = DataPacket::new(cid(), "x", 1, vec![0; 4]);
        p.priority = 0;
        assert_eq!(DataPacket::decode(&p.encode()).unwrap().priority, 0);
    }

    #[test]
    fn a_long_source_name_is_truncated_on_a_character_boundary() {
        // A multi-byte character straddling the 63-byte limit must not be cut in
        // half — that would emit invalid UTF-8.
        let name = format!("{}é", "x".repeat(62));
        let p = DataPacket::new(cid(), &name, 1, vec![]);
        let b = p.encode();
        let field = &b[44..108];
        let end = field.iter().position(|c| *c == 0).unwrap_or(64);
        assert!(
            std::str::from_utf8(&field[..end]).is_ok(),
            "the truncated name must still be valid UTF-8"
        );
        assert_eq!(end, 62, "the character that would not fit is dropped whole");
    }

    #[test]
    fn decoding_rejects_what_is_not_e131() {
        assert!(matches!(
            DataPacket::decode(&[0u8; 200]),
            Err(SacnError::NotE131)
        ));
        assert!(
            matches!(DataPacket::decode(&[0u8; 10]), Err(SacnError::NotE131)),
            "too short even for the identifier: ordinary traffic"
        );
        let mut cut = DataPacket::new(cid(), "x", 1, vec![0; 16]).encode();
        cut.truncate(60);
        assert!(
            matches!(DataPacket::decode(&cut), Err(SacnError::Malformed { .. })),
            "the identifier, then too short: a fault"
        );

        // A packet that *is* E1.31 but is wrong reports the field, not a blanket
        // rejection — that is the difference between noise and a fault.
        let mut broken = DataPacket::new(cid(), "x", 1, vec![0; 16]).encode();
        broken[0] = 0xFF;
        match DataPacket::decode(&broken) {
            Err(SacnError::Malformed { what, .. }) => assert_eq!(what, "preamble size"),
            other => panic!("expected a named field, got {other:?}"),
        }
    }

    #[test]
    fn a_truncated_packet_is_rejected_not_read_past() {
        let full = DataPacket::new(cid(), "x", 1, vec![3u8; 512]).encode();
        for len in [0usize, 1, 50, 125] {
            assert!(DataPacket::decode(&full[..len]).is_err(), "len {len}");
        }
        // A packet claiming more slots than it carries yields what it actually
        // has, rather than reading past the buffer.
        let short = &full[..DATA_HEADER_LEN + 10];
        let p = DataPacket::decode(short).unwrap();
        assert_eq!(p.slots.len(), 10);
    }

    // -----------------------------------------------------------------------
    // Sequence numbers — normative
    // -----------------------------------------------------------------------

    #[test]
    fn sequence_numbers_wrap_correctly() {
        assert!(sequence_accepted(1, 0), "the ordinary case");
        assert!(sequence_accepted(200, 199));
        assert!(!sequence_accepted(0, 0), "a duplicate is rejected");
        assert!(!sequence_accepted(5, 10), "an out-of-order packet");

        // The bug this exists to prevent: at 44 Hz the counter wraps every six
        // seconds, and a naive `incoming > last` would drop every packet after
        // the first wrap for the rest of the show.
        assert!(sequence_accepted(0, 255), "255 -> 0 must be accepted");
        assert!(sequence_accepted(3, 254), "254 -> 3 across the wrap");
        assert!(!sequence_accepted(254, 3), "and not the other way");
    }

    #[test]
    fn a_source_that_restarts_is_picked_up_again() {
        // A gap larger than the window means the source restarted or was gone
        // long enough that waiting out a timeout would be worse than resyncing.
        assert!(
            sequence_accepted(100, 200),
            "a large jump backwards resynchronizes"
        );
        assert!(!sequence_accepted(190, 200), "a small one does not");
    }

    #[test]
    fn every_sequence_pair_is_decided_consistently() {
        // Whatever the answer, it must be a pure function of the pair — no
        // hidden state, no dependence on evaluation order.
        for last in 0..=255u8 {
            for incoming in 0..=255u8 {
                assert_eq!(
                    sequence_accepted(incoming, last),
                    sequence_accepted(incoming, last)
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Sync
    // -----------------------------------------------------------------------

    #[test]
    fn sync_packets_round_trip() {
        let s = SyncPacket {
            cid: cid(),
            sequence: 17,
            sync_address: 7000,
        };
        let b = s.encode();
        assert_eq!(b.len(), 49, "a sync packet is 49 bytes");
        assert_eq!(&b[18..22], &[0, 0, 0, 8], "extended root vector");
        assert_eq!(&b[40..44], &[0, 0, 0, 1], "sync framing vector");
        assert_eq!(SyncPacket::decode(&b).unwrap(), s);
    }

    #[test]
    fn a_data_packet_is_not_mistaken_for_a_sync_packet() {
        let d = DataPacket::new(cid(), "x", 1, vec![0; 512]).encode();
        assert!(SyncPacket::decode(&d).is_err());
        let s = SyncPacket {
            cid: cid(),
            sequence: 0,
            sync_address: 1,
        }
        .encode();
        assert!(DataPacket::decode(&s).is_err());
    }

    #[test]
    fn a_cid_renders_as_a_uuid() {
        assert_eq!(
            cid().to_hyphenated(),
            "01234567-89ab-cdef-0123-456789abcdef"
        );
    }
}
