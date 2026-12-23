// SPDX-License-Identifier: MIT
//! MIDI Time Code (MIDI 1.0, MTC).
//!
//! Running time travels as **quarter-frame** messages, `F1 0nnn dddd`: eight
//! pieces, two per frame, so a whole timecode takes two frames to arrive and
//! describes the moment its first piece was sent. A **full-frame** `SysEx`,
//! `F0 7F 7F 01 01 hr mn sc fr F7`, carries a whole timecode at once, for
//! locating.

use crate::{FrameRate, Timecode};

/// The rate code MTC carries in the hour byte. MTC has four: 23.976 goes as
/// 24, 29.97 non-drop as 30, 30 drop-frame as drop-frame, and rates above 30
/// as their carried rate.
pub(crate) fn rate_code(rate: FrameRate) -> u8 {
    match rate.carried() {
        FrameRate::F25 => 1,
        FrameRate::F2997Df | FrameRate::F30Df => 2,
        FrameRate::F2997Nd | FrameRate::F30 => 3,
        _ => 0,
    }
}

pub(crate) fn rate_of(code: u8) -> FrameRate {
    match code & 3 {
        0 => FrameRate::F24,
        1 => FrameRate::F25,
        2 => FrameRate::F2997Df,
        _ => FrameRate::F30,
    }
}

/// The time in the four bytes `hr mn sc fr` that full frames and MIDI Machine
/// Control share. The bits above each field are flags or reserved.
pub(crate) fn time_of(hr: u8, mn: u8, sc: u8, fr: u8) -> Option<Timecode> {
    let rate = rate_of(hr >> 5);
    Timecode::new(hr & 0x1F, mn & 0x3F, sc & 0x3F, fr & 0x1F, rate).ok()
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

/// Sends MTC for a run of frames, each at its own time.
///
/// A locate is a full frame. Running, each pair of frames carries the eight
/// quarter frames of the first of them, a quarter of a frame apart — so a
/// follower, adding the two frames the pieces took, is on time. Above 30 fps
/// the label is the carried pair, and the second frame of each pair is not
/// sent.
#[derive(Clone, Debug, Default)]
pub struct MtcSender {
    /// The timecode whose pieces are going out, after its first four.
    group: Option<Timecode>,
}

impl MtcSender {
    /// A sender, waiting for its first frame.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The messages for one frame starting at time `at`, each with the time
    /// to send it.
    pub fn frame(&mut self, tc: Timecode, at: f64, locate: bool, out: &mut Vec<(f64, Vec<u8>)>) {
        if locate {
            out.push((at, full_frame(tc).to_vec()));
            self.group = None;
            return;
        }
        if !tc.frames().is_multiple_of(tc.rate.per_carried_frame()) {
            return;
        }
        let quarter = 1.0 / (tc.rate.carried().fps() * 4.0);
        let (from, pieces) = match self.group.take() {
            None => {
                self.group = Some(tc);
                (0, quarter_frames(tc))
            }
            Some(g) => (4, quarter_frames(g)),
        };
        for (i, msg) in pieces.iter().skip(from).take(4).enumerate() {
            #[allow(clippy::cast_precision_loss)]
            out.push((at + i as f64 * quarter, msg.to_vec()));
        }
    }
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
    /// Which pieces of this run have arrived, one bit each.
    seen: u8,
    last: Option<u8>,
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
        let reverse = match self.last.replace(piece) {
            Some(last) if piece == (last + 1) % 8 => false,
            Some(last) if piece == (last + 7) % 8 => true,
            _ => {
                // Out of sequence: a new run starts here.
                self.seen = 1 << piece;
                return None;
            }
        };
        // A run is the pieces of one time, first to last in its direction, so
        // the first starts it afresh: whatever was there was of another time.
        let (first, end) = if reverse { (7, 0) } else { (0, 7) };
        if piece == first {
            self.seen = 0;
        }
        self.seen |= 1 << piece;
        if piece != end || self.seen != 0xFF {
            return None;
        }
        self.seen = 0;
        let byte = |i: usize| {
            self.pieces.get(i * 2).copied().unwrap_or(0)
                | self.pieces.get(i * 2 + 1).copied().unwrap_or(0) << 4
        };
        let tc = time_of(byte(3), byte(2), byte(1), byte(0))?;
        Some(MtcEvent::Running {
            tc: if reverse { tc } else { tc.add_frames(2) },
            reverse,
        })
    }

    fn finish_sysex(&mut self) -> Option<MtcEvent> {
        let [0x7F, _, 0x01, 0x01, hr, mn, sc, fr] = self.sysex.as_slice() else {
            return None;
        };
        let tc = time_of(*hr, *mn, *sc, *fr)?;
        // A locate resets the quarter-frame sequence.
        self.seen = 0;
        self.last = None;
        Some(MtcEvent::Locate(tc))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// What the sender sends decodes back to the frames it was
    /// given, on time — a quarter frame apart, a time every two frames — and a
    /// locate is a full frame.
    #[test]
    #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
    fn mtc_out_decodes_back() {
        for rate in [
            FrameRate::F25,
            FrameRate::F2997Df,
            FrameRate::F30,
            FrameRate::F50,
        ] {
            let start = Timecode::new(1, 9, 59, 0, rate).unwrap();
            let step = 1.0 / rate.fps();
            let mut sender = MtcSender::new();
            let mut out = Vec::new();
            sender.frame(start, 0.0, true, &mut out);
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].1, full_frame(start).to_vec());
            for i in 1..=40 {
                sender.frame(start.add_frames(i), i as f64 * step, false, &mut out);
            }
            let mut dec = MtcDecoder::new();
            let mut times = Vec::new();
            for (at, msg) in &out {
                for b in msg {
                    match dec.feed(*b) {
                        Some(MtcEvent::Running { tc, reverse }) => {
                            assert!(!reverse);
                            times.push((*at, tc));
                        }
                        Some(MtcEvent::Locate(tc)) => assert_eq!(tc, start.carried()),
                        None => {}
                    }
                }
            }
            assert!(times.len() >= 8, "{rate:?}: {}", times.len());
            for (at, tc) in &times {
                // The last piece goes out three quarters of a carried frame
                // after the second frame of its pair starts; the time it
                // reports is the frame after that pair.
                let carried = 1.0 / rate.carried().fps();
                let now = at + carried / 4.0;
                let expected = tc.carried().seconds();
                assert!(
                    (now - (expected - start.carried().seconds())).abs() < 1e-6,
                    "{rate:?}: {tc} at {at}"
                );
            }
            let mut spacing = out.windows(2).skip(1).map(|w| w[1].0 - w[0].0);
            let quarter = 1.0 / (rate.carried().fps() * 4.0);
            assert!(spacing.all(|d| (d - quarter).abs() < 1e-9), "{rate:?}");
        }
    }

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

    fn pieces(dec: &mut MtcDecoder, tc: Timecode, order: &[usize]) -> Vec<MtcEvent> {
        order
            .iter()
            .flat_map(|i| quarter_frames(tc)[*i])
            .filter_map(|b| dec.feed(b))
            .collect()
    }

    /// A tape that turns round part-way through a set of pieces: the pieces
    /// of two times are never put together as one.
    #[test]
    fn turning_round_does_not_mix_two_times() {
        let a = Timecode::new(1, 0, 59, 23, FrameRate::F25).unwrap();
        let b = a.add_frames(2);
        let all = [0, 1, 2, 3, 4, 5, 6, 7];
        let mut dec = MtcDecoder::new();
        assert_eq!(pieces(&mut dec, a, &all).len(), 1);
        // Half of the next set, across the minute, then back.
        assert!(pieces(&mut dec, b, &[0, 1, 2, 3]).is_empty());
        assert_eq!(pieces(&mut dec, b, &[2, 1, 0]), []);
        // The first whole set in reverse is a time again.
        assert_eq!(
            pieces(&mut dec, a, &[7, 6, 5, 4, 3, 2, 1, 0]),
            [MtcEvent::Running {
                tc: a,
                reverse: true
            }]
        );
        // And forward again from the middle of a set.
        assert!(pieces(&mut dec, a, &[7, 6, 5, 4]).is_empty());
        assert_eq!(pieces(&mut dec, a, &[5, 6, 7]), []);
        assert_eq!(pieces(&mut dec, a, &all).len(), 1);
    }

    /// The bits above each field are flags or reserved, and are not part of
    /// the time.
    #[test]
    fn flag_bits_are_not_time() {
        let tc = Timecode::new(1, 2, 3, 4, FrameRate::F25).unwrap();
        let mut full = full_frame(tc);
        for (at, flag) in [(6, 0x40), (7, 0x40), (8, 0x60)] {
            full[at] |= flag;
        }
        let mut dec = MtcDecoder::new();
        let got: Vec<_> = full.iter().filter_map(|b| dec.feed(*b)).collect();
        assert_eq!(got, [MtcEvent::Locate(tc)]);
        let mut dec = MtcDecoder::new();
        let mut got = None;
        for (i, mut msg) in quarter_frames(tc).into_iter().enumerate() {
            msg[1] |= [0, 0b1110, 0, 0b1100, 0, 0b1100, 0, 0b1000][i];
            for b in msg {
                got = dec.feed(b).or(got);
            }
        }
        assert_eq!(
            got,
            Some(MtcEvent::Running {
                tc: tc.add_frames(2),
                reverse: false
            })
        );
    }
}
