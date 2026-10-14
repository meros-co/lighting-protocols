// SPDX-License-Identifier: AGPL-3.0-only
//! MIDI Time Code (MIDI 1.0, MTC).
//!
//! Running time travels as **quarter-frame** messages, `F1 0nnn dddd`: eight
//! pieces, two per frame, so a whole timecode takes two frames to arrive and
//! describes the moment its first piece was sent. A **full-frame** `SysEx`,
//! `F0 7F 7F 01 01 hr mn sc fr F7`, carries a whole timecode at once, for
//! locating.

use crate::{FrameRate, Timecode};

/// The rate code MTC carries in the hour byte. MTC has four: 23.976 goes as
/// 24, 29.97 non-drop as 30, and rates above 30 as their carried rate.
fn rate_code(rate: FrameRate) -> u8 {
    match rate.carried() {
        FrameRate::F25 => 1,
        FrameRate::F2997Df => 2,
        FrameRate::F2997Nd | FrameRate::F30 => 3,
        _ => 0,
    }
}

fn rate_of(code: u8) -> FrameRate {
    match code & 3 {
        0 => FrameRate::F24,
        1 => FrameRate::F25,
        2 => FrameRate::F2997Df,
        _ => FrameRate::F30,
    }
}

/// The eight quarter-frame messages for a timecode, in forward order.
///
/// MTC has no code for 29.97 non-drop; it is sent as 30. Above 30 fps the
/// label is the pair it falls in, at the carried rate.
#[must_use]
pub fn quarter_frames(tc: Timecode) -> [[u8; 2]; 8] {
    let tc = tc.carried();
    let hour = tc.h | rate_code(tc.rate) << 5;
    let values = [tc.f, tc.s, tc.m, hour];
    let mut out = [[0u8; 2]; 8];
    for (piece, slot) in out.iter_mut().enumerate() {
        let v = values.get(piece / 2).copied().unwrap_or(0);
        let nibble = if piece % 2 == 0 { v & 0x0F } else { v >> 4 };
        let piece = u8::try_from(piece).unwrap_or(0);
        *slot = [0xF1, piece << 4 | nibble];
    }
    out
}

/// The full-frame `SysEx` for a timecode: above 30 fps, the pair it falls
/// in.
#[must_use]
pub fn full_frame(tc: Timecode) -> [u8; 10] {
    let tc = tc.carried();
    [
        0xF0,
        0x7F,
        0x7F,
        0x01,
        0x01,
        tc.h | rate_code(tc.rate) << 5,
        tc.m,
        tc.s,
        tc.f,
        0xF7,
    ]
}

/// What the decoder found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MtcEvent {
    /// Running time from a completed set of quarter frames. Forward, it is the
    /// time **now**: the eight pieces took two frames to send, and those two
    /// frames are added.
    Running {
        /// The time.
        tc: Timecode,
        /// Pieces arrived in descending order.
        reverse: bool,
    },
    /// A full frame: locate here.
    Locate(Timecode),
}

/// Decodes MTC from a MIDI byte stream. Other messages are ignored; a
/// real-time byte (`F8`–`FF`) in the middle of a `SysEx` is ignored too, as MIDI
/// requires.
#[derive(Clone, Debug, Default)]
pub struct MtcDecoder {
    pieces: [u8; 8],
    seen: u8,
    last: Option<u8>,
    reverse: bool,
    status: Option<u8>,
    sysex: Vec<u8>,
}

impl MtcDecoder {
    /// A decoder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one byte.
    pub fn feed(&mut self, byte: u8) -> Option<MtcEvent> {
        if byte >= 0xF8 {
            return None;
        }
        if byte & 0x80 != 0 {
            if byte == 0xF7 && self.status == Some(0xF0) {
                self.status = None;
                return self.finish_sysex();
            }
            self.status = Some(byte);
            self.sysex.clear();
            return None;
        }
        match self.status {
            Some(0xF1) => {
                self.status = None;
                self.quarter(byte)
            }
            Some(0xF0) => {
                if self.sysex.len() < 16 {
                    self.sysex.push(byte);
                }
                None
            }
            _ => None,
        }
    }

    fn quarter(&mut self, data: u8) -> Option<MtcEvent> {
        let piece = data >> 4 & 7;
        if let Some(slot) = self.pieces.get_mut(usize::from(piece)) {
            *slot = data & 0x0F;
        }
        let expected_forward = self.last.map(|l| (l + 1) % 8);
        let expected_reverse = self.last.map(|l| (l + 7) % 8);
        if Some(piece) == expected_forward {
            self.reverse = false;
            self.seen = self.seen.saturating_add(1);
        } else if Some(piece) == expected_reverse {
            self.reverse = true;
            self.seen = self.seen.saturating_add(1);
        } else {
            self.seen = 1;
        }
        self.last = Some(piece);
        let complete = self.seen >= 8 && piece == if self.reverse { 0 } else { 7 };
        if !complete {
            return None;
        }
        let byte = |i: usize| {
            self.pieces.get(i * 2).copied().unwrap_or(0)
                | self.pieces.get(i * 2 + 1).copied().unwrap_or(0) << 4
        };
        let hour = byte(3);
        let rate = rate_of(hour >> 5);
        let tc = Timecode::new(hour & 0x1F, byte(2), byte(1), byte(0), rate).ok()?;
        Some(MtcEvent::Running {
            tc: if self.reverse { tc } else { tc.add_frames(2) },
            reverse: self.reverse,
        })
    }

    fn finish_sysex(&mut self) -> Option<MtcEvent> {
        let [0x7F, _, 0x01, 0x01, hr, mn, sc, fr] = self.sysex.as_slice() else {
            return None;
        };
        let tc = Timecode::new(hr & 0x1F, *mn, *sc, *fr, rate_of(hr >> 5)).ok()?;
        // A locate resets the quarter-frame sequence.
        self.seen = 0;
        self.last = None;
        Some(MtcEvent::Locate(tc))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn quarter_frames_round_trip_and_add_two_frames() {
        for rate in [
            FrameRate::F24,
            FrameRate::F25,
            FrameRate::F2997Df,
            FrameRate::F30,
        ] {
            let tc = Timecode::new(13, 9, 59, 20, rate).unwrap();
            let mut dec = MtcDecoder::new();
            let mut got = None;
            for msg in quarter_frames(tc) {
                for b in msg {
                    if let Some(e) = dec.feed(b) {
                        got = Some(e);
                    }
                }
            }
            assert_eq!(
                got,
                Some(MtcEvent::Running {
                    tc: tc.add_frames(2),
                    reverse: false
                }),
                "{rate:?}"
            );
        }
    }

    /// MTC has four rate codes: 23.976 goes as 24, and rates above 30 as
    /// their carried rate, one label per pair of frames.
    #[test]
    fn other_rates_go_as_the_rate_mtc_has() {
        let carried = |tc: Timecode| {
            let mut dec = MtcDecoder::new();
            let mut got = None;
            for b in full_frame(tc) {
                got = dec.feed(b).or(got);
            }
            match got {
                Some(MtcEvent::Locate(t)) => t,
                other => panic!("{other:?}"),
            }
        };
        let at = |f, rate| Timecode::new(13, 9, 59, f, rate).unwrap();
        assert_eq!(carried(at(23, FrameRate::F23976)), at(23, FrameRate::F24));
        assert_eq!(carried(at(49, FrameRate::F50)), at(24, FrameRate::F25));
        assert_eq!(carried(at(59, FrameRate::F60)), at(29, FrameRate::F30));
        assert_eq!(
            carried(at(58, FrameRate::F5994Df)),
            at(29, FrameRate::F2997Df)
        );
        assert_eq!(full_frame(at(10, FrameRate::F5994Nd))[5] >> 5, 3, "as 30");
        // Quarter frames carry the pair too.
        let mut dec = MtcDecoder::new();
        let mut got = None;
        for msg in quarter_frames(at(40, FrameRate::F50)) {
            for b in msg {
                got = dec.feed(b).or(got);
            }
        }
        assert_eq!(
            got,
            Some(MtcEvent::Running {
                tc: at(20, FrameRate::F25).add_frames(2),
                reverse: false
            })
        );
    }

    #[test]
    fn reverse_order_is_reported() {
        let tc = Timecode::new(1, 2, 3, 4, FrameRate::F25).unwrap();
        let mut dec = MtcDecoder::new();
        let mut got = None;
        for msg in quarter_frames(tc).iter().rev() {
            for b in msg {
                got = dec.feed(*b).or(got);
            }
        }
        assert_eq!(got, Some(MtcEvent::Running { tc, reverse: true }));
    }

    #[test]
    fn full_frames_locate_and_realtime_bytes_are_ignored() {
        let tc = Timecode::new(23, 59, 59, 29, FrameRate::F2997Df).unwrap();
        let mut dec = MtcDecoder::new();
        let mut got = None;
        for (i, b) in full_frame(tc).iter().enumerate() {
            if i == 4 {
                assert_eq!(dec.feed(0xF8), None, "a clock inside the SysEx");
            }
            got = dec.feed(*b).or(got);
        }
        assert_eq!(got, Some(MtcEvent::Locate(tc)));
        // A partial set of quarter frames yields nothing.
        let mut dec = MtcDecoder::new();
        for msg in &quarter_frames(tc)[..7] {
            for b in msg {
                assert_eq!(dec.feed(*b), None);
            }
        }
        // Other SysEx is not MTC.
        let mut dec = MtcDecoder::new();
        for b in [0xF0, 0x43, 0x10, 0x01, 0xF7] {
            assert_eq!(dec.feed(b), None);
        }
    }
}
