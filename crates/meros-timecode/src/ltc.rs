// SPDX-License-Identifier: MIT
//! Linear timecode (SMPTE ST 12-1): 80-bit frames, biphase-mark coded as
//! audio.
//!
//! # The frame
//!
//! Bits 0–63 carry BCD time, flags and 32 user bits; bits 64–79 are the sync
//! word `0011 1111 1111 1101`. The sync word is asymmetric, so it finds the
//! frame boundary *and* tells which way the tape is running. One flag is the
//! **polarity correction bit** — bit 27, or bit 59 at 25 fps — set so every
//! frame holds an even number of zeros; a decoder that finds an odd count has
//! a corrupted frame and rejects it. A generator that never sets it leaves
//! about half its frames odd: once a source shows that, its odd frames are
//! read when their time follows the frame before.
//!
//! # Biphase mark
//!
//! The level changes at every bit boundary, and again mid-bit for a `1`. So a
//! `0` is one long interval between zero crossings and a `1` is two short ones,
//! whatever the speed and whichever the polarity.

use std::collections::VecDeque;

use crate::{FrameRate, Timecode};

/// The sync word, in transmission order.
const SYNC: [u8; 16] = [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1];

/// Mask for an 80-bit window.
const WINDOW: u128 = (1 << 80) - 1;

fn sync_pattern(reversed: bool) -> u128 {
    let mut p = 0u128;
    for i in 0..16 {
        let b = if reversed {
            SYNC.get(15 - i)
        } else {
            SYNC.get(i)
        };
        p = (p << 1) | u128::from(*b.unwrap_or(&0));
    }
    p
}

/// One decoded or to-be-encoded frame's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LtcFrame {
    /// Hours.
    pub h: u8,
    /// Minutes.
    pub m: u8,
    /// Seconds.
    pub s: u8,
    /// Frames.
    pub f: u8,
    /// The drop-frame flag.
    pub drop_frame: bool,
    /// The color-frame flag.
    pub color_frame: bool,
    /// The 32 user bits, first group in the low nibble.
    pub user: u32,
}

impl LtcFrame {
    /// The fields of a timecode, no user bits. Above 30 fps, the pair it
    /// falls in ([`Timecode::carried`]).
    #[must_use]
    pub fn of(tc: Timecode) -> Self {
        let tc = tc.carried();
        Self {
            h: tc.h,
            m: tc.m,
            s: tc.s,
            f: tc.f,
            drop_frame: tc.rate.is_drop(),
            color_frame: false,
            user: 0,
        }
    }

    /// The timecode at a rate the receiver knows or measured. LTC carries the
    /// drop flag but not the rate itself. Above 30 fps, the first frame of
    /// the pair.
    ///
    /// # Errors
    /// As [`Timecode::new`].
    pub fn timecode(self, rate: FrameRate) -> Result<Timecode, crate::TimecodeError> {
        Timecode::uncarried(self.h, self.m, self.s, self.f, rate)
    }

    /// The 80 bits, index 0 transmitted first, with the polarity bit set for
    /// `rate`.
    #[must_use]
    pub fn bits(self, rate: FrameRate) -> [u8; 80] {
        let mut b = [0u8; 80];
        let mut put = |at: usize, width: usize, value: u32| {
            for i in 0..width {
                if let Some(slot) = b.get_mut(at + i) {
                    *slot = u8::from(value >> i & 1 == 1);
                }
            }
        };
        let user = |n: u32| self.user >> (4 * n) & 0xF;
        put(0, 4, u32::from(self.f % 10));
        put(4, 4, user(0));
        put(8, 2, u32::from(self.f / 10));
        put(10, 1, u32::from(self.drop_frame));
        put(11, 1, u32::from(self.color_frame));
        put(12, 4, user(1));
        put(16, 4, u32::from(self.s % 10));
        put(20, 4, user(2));
        put(24, 3, u32::from(self.s / 10));
        put(28, 4, user(3));
        put(32, 4, u32::from(self.m % 10));
        put(36, 4, user(4));
        put(40, 3, u32::from(self.m / 10));
        put(44, 4, user(5));
        put(48, 4, u32::from(self.h % 10));
        put(52, 4, user(6));
        put(56, 2, u32::from(self.h / 10));
        put(60, 4, user(7));
        for (i, s) in SYNC.iter().enumerate() {
            if let Some(slot) = b.get_mut(64 + i) {
                *slot = *s;
            }
        }
        if odd_zeros(&b)
            && let Some(slot) = b.get_mut(polarity_bit(rate))
        {
            *slot = 1;
        }
        b
    }

    /// Read a frame from 80 bits in transmission order. `None` if the polarity
    /// bit disagrees or a field is not valid BCD in range.
    #[must_use]
    pub fn from_bits(b: &[u8; 80]) -> Option<Self> {
        if odd_zeros(b) {
            return None;
        }
        Self::fields(b)
    }

    /// The fields, whatever the polarity bit says. `None` if one is not valid
    /// BCD in range.
    fn fields(b: &[u8; 80]) -> Option<Self> {
        let get = |at: usize, width: usize| -> u32 {
            (0..width).fold(0, |v, i| v | u32::from(*b.get(at + i).unwrap_or(&0)) << i)
        };
        let digit = |units: u32, tens: u32, max: u32| {
            (units <= 9 && tens * 10 + units <= max)
                .then(|| u8::try_from(tens * 10 + units).ok())?
        };
        let user = [4, 12, 20, 28, 36, 44, 52, 60]
            .iter()
            .zip(0u32..)
            .fold(0u32, |u, (at, n)| u | get(*at, 4) << (4 * n));
        Some(Self {
            f: digit(get(0, 4), get(8, 2), 29)?,
            drop_frame: get(10, 1) == 1,
            color_frame: get(11, 1) == 1,
            s: digit(get(16, 4), get(24, 3), 59)?,
            m: digit(get(32, 4), get(40, 3), 59)?,
            h: digit(get(48, 4), get(56, 2), 23)?,
            user,
        })
    }
}

impl LtcFrame {
    /// Whether this label is the one after `before`, at whatever rate they
    /// run: the next frame of the same second, or the first of the next.
    fn follows(self, before: Self) -> bool {
        let second = |x: Self| (u32::from(x.h) * 60 + u32::from(x.m)) * 60 + u32::from(x.s);
        if self.drop_frame != before.drop_frame {
            return false;
        }
        if second(self) == second(before) {
            return self.f == before.f + 1;
        }
        let dropped = self.drop_frame && self.s == 0 && !self.m.is_multiple_of(10);
        second(self) == (second(before) + 1) % 86_400
            && self.f == if dropped { 2 } else { 0 }
            && matches!(before.f, 23 | 24 | 29)
    }
}

/// Whether 80 bits hold an odd number of zeros — equivalently, of ones.
fn odd_zeros(b: &[u8; 80]) -> bool {
    b.iter().map(|x| u32::from(*x)).sum::<u32>() % 2 == 1
}

fn polarity_bit(rate: FrameRate) -> usize {
    if rate.carried() == FrameRate::F25 {
        59
    } else {
        27
    }
}

/// Generates LTC audio.
///
/// Bit edges are placed on a fractional clock that never resets, so an hour
/// of 29.97 generates exactly as many samples as an hour of 29.97 takes — no
/// drift, however long it runs.
#[derive(Clone, Debug)]
pub struct LtcEncoder {
    sample_rate: f64,
    amplitude: f32,
    level: f32,
    /// Where the next bit starts, in samples since the encoder began.
    cursor: f64,
    /// The next sample to emit.
    next: u64,
}

impl LtcEncoder {
    /// An encoder at a sample rate, with a peak level.
    #[must_use]
    pub fn new(sample_rate: f64, amplitude: f32) -> Self {
        Self {
            sample_rate,
            amplitude,
            level: 1.0,
            cursor: 0.0,
            next: 0,
        }
    }

    /// Samples emitted so far.
    #[must_use]
    pub fn samples(&self) -> u64 {
        self.next
    }

    /// Append one frame's samples: one word's, which above 30 fps is a pair
    /// of frames' worth.
    pub fn frame(&mut self, frame: LtcFrame, rate: FrameRate, out: &mut Vec<f32>) {
        let bit_len = self.sample_rate / (rate.carried().fps() * 80.0);
        for bit in frame.bits(rate) {
            self.level = -self.level;
            let start = self.cursor;
            let mid = start + bit_len / 2.0;
            let end = start + bit_len;
            let mut flipped = false;
            #[allow(clippy::cast_precision_loss)]
            while (self.next as f64) < end {
                #[allow(clippy::cast_precision_loss)]
                if bit == 1 && !flipped && self.next as f64 >= mid {
                    self.level = -self.level;
                    flipped = true;
                }
                out.push(self.level * self.amplitude);
                self.next += 1;
            }
            if bit == 1 && !flipped {
                self.level = -self.level;
            }
            self.cursor = end;
        }
    }
}

impl LtcEncoder {
    /// Silence up to sample `sample`, where the next word then starts: a
    /// sender's gap after a stop or a locate.
    pub fn silence_until(&mut self, sample: u64, out: &mut Vec<f32>) {
        // Bounded: up to the sample asked for.
        while self.next < sample {
            out.push(0.0);
            self.next += 1;
        }
        #[allow(clippy::cast_precision_loss)]
        let at = sample as f64;
        self.cursor = self.cursor.max(at);
    }
}

/// Sends LTC for a run of frames, each placed at the sample its time falls
/// on: the frame boundary aligned to the tick that crosses it.
///
/// The first frame sets where sample zero is. Running, words follow one
/// another on the encoder's own fractional clock, so a long run never
/// drifts; a frame that would start more than half a bit late — after a stop
/// or a locate — is preceded by silence up to its time. Above 30 fps a word
/// carries a pair, and the second frame of each pair is not sent.
#[derive(Clone, Debug)]
pub struct LtcSender {
    encoder: LtcEncoder,
    sample_rate: f64,
    origin: Option<f64>,
}

impl LtcSender {
    /// A sender at a sample rate and peak level.
    #[must_use]
    pub fn new(sample_rate: f64, amplitude: f32) -> Self {
        Self {
            encoder: LtcEncoder::new(sample_rate, amplitude),
            sample_rate,
            origin: None,
        }
    }

    /// The time of sample zero, once the first frame has set it.
    #[must_use]
    pub fn origin(&self) -> Option<f64> {
        self.origin
    }

    /// Samples written so far.
    #[must_use]
    pub fn samples(&self) -> u64 {
        self.encoder.samples()
    }

    /// The samples up to and through one frame starting at time `at`.
    pub fn frame(&mut self, tc: Timecode, at: f64, out: &mut Vec<f32>) {
        if !tc.frames().is_multiple_of(tc.rate.per_carried_frame()) {
            return;
        }
        let origin = *self.origin.get_or_insert(at);
        let target = (at - origin) * self.sample_rate;
        let half_bit = self.sample_rate / (tc.rate.carried().fps() * 160.0);
        if target - self.encoder.cursor > half_bit {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            self.encoder.silence_until(target.round() as u64, out);
            self.encoder.cursor = target;
        }
        self.encoder.frame(LtcFrame::of(tc), tc.rate, out);
    }
}

/// Which way the source is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Playing.
    Forward,
    /// Rewinding or shuttling backwards.
    Reverse,
}

/// A frame the decoder found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decoded {
    /// Its fields.
    pub frame: LtcFrame,
    /// Which way the source was running.
    pub direction: Direction,
    /// The sample at which the frame began, in the order it was heard.
    pub start: u64,
    /// The sample at which the frame ended.
    pub at: u64,
    /// Samples since the previous frame, if there was one: the source's speed
    /// is `sample_rate / period / fps`.
    pub period: Option<f64>,
}

impl Decoded {
    /// The time **now**, at a rate the receiver knows: a frame is decoded as
    /// its last bit arrives, which is when the next frame starts — one frame
    /// on in the direction of travel, or one pair above 30 fps. Reporting the
    /// decoded label instead puts everything that follows a frame late.
    ///
    /// # Errors
    /// As [`Timecode::new`].
    pub fn now(&self, rate: FrameRate) -> Result<Timecode, crate::TimecodeError> {
        let tc = self.frame.timecode(rate)?;
        let step = i64::from(rate.per_carried_frame());
        Ok(match self.direction {
            Direction::Forward => tc.add_frames(step),
            Direction::Reverse => tc.add_frames(-step),
        })
    }
}

/// Why a stretch of input produced nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeHealth {
    /// Zero crossings seen: a signal is present.
    pub crossings: u64,
    /// Frames rejected by the polarity bit or a field out of range.
    pub rejected: u64,
    /// Frames decoded.
    pub frames: u64,
}

impl DecodeHealth {
    /// "Signal present but undecodable" as distinct from "no signal" —
    /// different problems with different fixes.
    #[must_use]
    pub fn undecodable(&self) -> bool {
        self.crossings > 200 && self.frames == 0
    }
}

/// How fast the measured level falls when the signal does, in seconds.
const LEVEL_FALL: f64 = 0.02;

/// The share of the level a crossing must go past zero to count, so noise
/// riding on an edge is not more edges.
const HYSTERESIS: f32 = 0.1;

/// The least a crossing must go past zero to count: -66 dBFS. Below it an
/// input is quiet, whatever its hiss.
const QUIET: f32 = 0.000_5;

/// An interval this many times the longest recent one is a gap.
const GAP: f64 = 3.0;

/// A change of the longest interval by this much is a change of what a whole
/// bit is, well past any change of speed.
const RESCALED: f64 = 1.5;

/// The parity of the last frames that a source is judged by.
const JUDGED: u32 = 8;

/// Frames whose rate is averaged.
const RATE_FRAMES: usize = 25;

/// Decodes LTC audio.
///
/// 1. High-pass at 100 Hz, then measure zero-crossing intervals, interpolated
///    to a fraction of a sample. A crossing counts once the signal has gone
///    clearly past zero, by a share of its own level.
/// 2. An adaptive threshold: three quarters of the recent longest interval,
///    which is a whole bit.
///    When that changes at a stroke, the bits read before it are dropped.
/// 3. A short interval is half of a `1` and waits for its pair; a long one is a
///    `0`, and also re-aligns the pairing.
/// 4. The sync word, found at the end of the window, completes a forward frame;
///    found reversed at its start, a reverse one.
/// 5. The polarity bit is checked and the frame rejected if it fails, unless
///    the source has shown it does not set the bit: then a frame that fails
///    is read if it follows the one before.
#[derive(Clone, Debug)]
pub struct LtcDecoder {
    sample_rate: f64,
    hp: (f32, f32, f32),
    last: f32,
    position: f64,
    /// Which side of zero the signal is on, once it has gone clearly past.
    positive: bool,
    /// Where it last crossed towards the other side.
    crossed: Option<f64>,
    level: f32,
    fall: f32,
    last_crossing: Option<f64>,
    recent: Vec<f64>,
    half: bool,
    window: u128,
    count: u32,
    /// Where each of the last 80 bits began.
    starts: VecDeque<f64>,
    /// Where the bit being read began, and ended.
    bit_start: f64,
    bit_end: f64,
    last_frame: Option<u64>,
    /// The last frame read, and which way it ran.
    previous: Option<(LtcFrame, Direction)>,
    /// One bit for each of the last [`JUDGED`] whole frames, newest lowest:
    /// set if it failed the polarity bit and yet followed the one before.
    unprotected: u32,
    /// The last label whole or not, that `unprotected` is judged against.
    label: Option<LtcFrame>,
    periods: VecDeque<f64>,
    /// Frames per labeled second, seen where the frame number wrapped.
    counted: Option<u8>,
    /// How the decode is going.
    pub health: DecodeHealth,
}

impl LtcDecoder {
    /// A decoder at a sample rate.
    #[must_use]
    pub fn new(sample_rate: f64) -> Self {
        let rc = 1.0 / (2.0 * std::f64::consts::PI * 100.0);
        let dt = 1.0 / sample_rate;
        #[allow(clippy::cast_possible_truncation)]
        let a = (rc / (rc + dt)) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let fall = (-1.0 / (LEVEL_FALL * sample_rate)).exp() as f32;
        Self {
            sample_rate,
            hp: (a, 0.0, 0.0),
            last: 0.0,
            position: 0.0,
            positive: true,
            crossed: None,
            level: 0.0,
            fall,
            last_crossing: None,
            recent: Vec::new(),
            half: false,
            window: 0,
            count: 0,
            starts: VecDeque::new(),
            bit_start: 0.0,
            bit_end: 0.0,
            last_frame: None,
            previous: None,
            unprotected: 0,
            label: None,
            periods: VecDeque::new(),
            counted: None,
            health: DecodeHealth::default(),
        }
    }

    /// The sample rate.
    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Feed samples; returns the frames completed in them.
    pub fn feed(&mut self, samples: &[f32]) -> Vec<Decoded> {
        let mut out = Vec::new();
        for &x in samples {
            let (a, px, py) = self.hp;
            let y = a * (py + x - px);
            self.hp = (a, x, y);
            self.level = (self.level * self.fall).max(y.abs());
            if (self.last < 0.0) != (y < 0.0) {
                // Interpolate where the crossing fell between the two samples.
                let frac = f64::from(self.last / (self.last - y)).clamp(0.0, 1.0);
                self.crossed = Some(self.position - 1.0 + frac);
            }
            let past = if self.positive { -y } else { y };
            if past > (self.level * HYSTERESIS).max(QUIET) {
                self.positive = !self.positive;
                let at = self.crossed.unwrap_or(self.position);
                if let Some(prev) = self.last_crossing {
                    self.interval(prev, at, &mut out);
                }
                self.last_crossing = Some(at);
                self.health.crossings += 1;
            }
            self.last = y;
            self.position += 1.0;
        }
        out
    }

    /// The rate the source runs at, once a few frames have arrived: 23.976,
    /// 24, 25, 29.97 or 30, with its drop flag. LTC does not say it.
    ///
    /// The count of frames where the frame number wraps — 23 to 0 is 24 —
    /// holds however far off speed the source runs; the period then tells
    /// 23.976 from 24 and 29.97 from 30. Until a wrap has been seen the period
    /// decides alone. Above 30 fps this is the carried rate.
    #[must_use]
    pub fn rate(&self) -> Option<FrameRate> {
        if self.periods.len() < 4 {
            return None;
        }
        let (frame, _) = self.previous?;
        #[allow(clippy::cast_precision_loss)]
        let period = self.periods.iter().sum::<f64>() / self.periods.len() as f64;
        let fps = self.sample_rate / period;
        let candidates: &[FrameRate] = match (self.counted, frame.drop_frame) {
            (Some(24), _) => &[FrameRate::F23976, FrameRate::F24],
            (Some(25), _) => &[FrameRate::F25],
            (_, true) => &[FrameRate::F2997Df, FrameRate::F30Df],
            (Some(30), false) => &[FrameRate::F2997Nd, FrameRate::F30],
            _ => &[
                FrameRate::F23976,
                FrameRate::F24,
                FrameRate::F25,
                FrameRate::F2997Nd,
                FrameRate::F30,
            ],
        };
        let off = |r: &FrameRate| (r.fps() - fps).abs();
        candidates
            .iter()
            .min_by(|a, b| off(a).total_cmp(&off(b)))
            .copied()
    }

    /// Forget the bits read so far: the next frame is one read whole.
    fn restart(&mut self) {
        self.half = false;
        self.count = 0;
    }

    /// Between two crossings.
    fn interval(&mut self, from: f64, to: f64, out: &mut Vec<Decoded>) {
        let len = to - from;
        self.bit_end = to;
        let longest = |recent: &[f64]| recent.iter().copied().fold(0.0, f64::max);
        let before = longest(&self.recent);
        if before > 0.0 && len > before * GAP {
            // Silence, not a bit: what follows is measured afresh.
            self.recent.clear();
            self.restart();
            return;
        }
        self.recent.push(len);
        if self.recent.len() > 32 {
            self.recent.remove(0);
        }
        let longest = longest(&self.recent);
        // A whole bit is not what it was taken for, as when the first bits
        // heard were all ones: those bits were misread.
        if longest > before * RESCALED || longest < before / RESCALED {
            self.restart();
        }
        let threshold = 0.75 * longest;
        if len >= threshold {
            // A whole bit: a zero. A dangling half before it was misaligned.
            self.half = false;
            self.bit_start = from;
            self.bit(0, out);
        } else if self.half {
            self.half = false;
            self.bit(1, out);
        } else {
            self.half = true;
            self.bit_start = from;
        }
    }

    /// Read 80 bits as a frame, or `None` if they are not to be trusted.
    fn read(&mut self, bits: &[u8; 80], direction: Direction) -> Option<LtcFrame> {
        let frame = LtcFrame::fields(bits)?;
        let follows = self.label.replace(frame).is_some_and(|p| match direction {
            Direction::Forward => frame.follows(p),
            Direction::Reverse => p.follows(frame),
        });
        let odd = odd_zeros(bits);
        self.unprotected =
            (self.unprotected << 1 | u32::from(odd && follows)) & ((1 << JUDGED) - 1);
        // One such frame among good ones is a corrupted user bit. Two in a
        // few is a source that does not set the polarity bit.
        (!odd || (follows && self.unprotected.count_ones() >= 2)).then_some(frame)
    }

    /// Learn the rate from a frame.
    fn measure(&mut self, frame: LtcFrame, direction: Direction, period: Option<f64>) {
        if let Some(p) = period {
            self.periods.push_back(p);
            if self.periods.len() > RATE_FRAMES {
                self.periods.pop_front();
            }
        }
        if let Some((before, _)) = self.previous.replace((frame, direction)) {
            let wrapped = match direction {
                Direction::Forward => (frame.f < before.f).then_some(before.f),
                Direction::Reverse => (frame.f > before.f).then_some(frame.f),
            };
            if let Some(top) = wrapped {
                self.counted = Some(top + 1);
            }
        }
    }

    fn bit(&mut self, b: u8, out: &mut Vec<Decoded>) {
        self.window = ((self.window << 1) | u128::from(b)) & WINDOW;
        self.count = self.count.saturating_add(1);
        self.starts.push_back(self.bit_start);
        if self.starts.len() > 80 {
            self.starts.pop_front();
        }
        if self.count < 80 {
            return;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let at = self.bit_end.max(0.0).round() as u64;
        let direction = if self.window & 0xFFFF == sync_pattern(false) {
            Direction::Forward
        } else if (self.window >> 64) & 0xFFFF == sync_pattern(true) {
            Direction::Reverse
        } else {
            return;
        };
        let mut bits = [0u8; 80];
        for (i, slot) in bits.iter_mut().enumerate() {
            // Forward, transmission bit i is window bit 79 - i. Reverse, bits
            // arrived in the order 79, 78, …, 0, so it is window bit i.
            let shift = match direction {
                Direction::Forward => 79 - i,
                Direction::Reverse => i,
            };
            *slot = u8::from((self.window >> shift) & 1 == 1);
        }
        self.count = 0;
        match self.read(&bits, direction) {
            Some(frame) => {
                #[allow(clippy::cast_precision_loss)]
                let period = self.last_frame.map(|p| at.saturating_sub(p) as f64);
                self.last_frame = Some(at);
                self.health.frames += 1;
                self.measure(frame, direction, period);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let start = self.starts.front().map_or(0, |s| s.max(0.0).round() as u64);
                out.push(Decoded {
                    frame,
                    direction,
                    start,
                    at,
                    period,
                });
            }
            None => self.health.rejected += 1,
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::float_cmp,
    clippy::naive_bytecount,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    /// Successive labels LTC carries: every frame, or every pair above
    /// 30 fps.
    fn frames(from: Timecode, n: i64) -> Vec<Timecode> {
        let step = i64::from(from.rate.per_carried_frame());
        (0..n).map(|i| from.add_frames(i * step)).collect()
    }

    fn encode(rate: FrameRate, tcs: &[Timecode], sample_rate: f64) -> Vec<f32> {
        let mut enc = LtcEncoder::new(sample_rate, 0.5);
        let mut out = Vec::new();
        for tc in tcs {
            enc.frame(LtcFrame::of(*tc), rate, &mut out);
        }
        out
    }

    #[test]
    fn a_frame_round_trips_through_its_bits() {
        let tc = Timecode::new(23, 59, 58, 24, FrameRate::F25).unwrap();
        let mut f = LtcFrame::of(tc);
        f.user = 0xDEAD_BEEF;
        f.color_frame = true;
        for rate in FrameRate::ALL {
            let bits = f.bits(rate);
            assert_eq!(
                bits.iter().filter(|b| **b == 0).count() % 2,
                0,
                "even zeros"
            );
            assert_eq!(&bits[64..], &SYNC);
            assert_eq!(LtcFrame::from_bits(&bits), Some(f));
        }
    }

    /// Synthesized LTC at every rate decodes, at nominal speed, at ±10%, and
    /// in reverse; a corrupted frame is rejected.
    #[test]
    fn ltc_decodes_at_any_speed_either_way() {
        for rate in FrameRate::ALL {
            let start = Timecode::new(10, 9, 59, 20, rate).unwrap();
            let tcs = frames(start, 20);
            for speed in [1.0, 0.9, 1.1] {
                // Generated at a sample rate scaled by 1/speed, decoded at the
                // nominal one: the tape runs `speed` times as fast.
                let audio = encode(rate, &tcs, SR / speed);
                let mut dec = LtcDecoder::new(SR);
                let got = dec.feed(&audio);
                let decoded: Vec<Timecode> = got
                    .iter()
                    .map(|d| d.frame.timecode(rate).unwrap())
                    .collect();
                assert!(got.iter().all(|d| d.direction == Direction::Forward));
                assert!(
                    decoded.len() >= 18,
                    "{rate:?} ×{speed}: {} frames",
                    decoded.len()
                );
                let offset = tcs.iter().position(|t| *t == decoded[0]).unwrap();
                assert_eq!(
                    decoded,
                    tcs[offset..offset + decoded.len()],
                    "{rate:?} ×{speed}"
                );
                let period = got.last().unwrap().period.unwrap();
                let measured = SR / period / rate.carried().fps();
                assert!(
                    (measured - speed).abs() < 0.01,
                    "{rate:?}: speed {measured}"
                );
            }
            // Reverse: the same audio played backwards.
            let mut audio = encode(rate, &tcs, SR);
            audio.reverse();
            let got = LtcDecoder::new(SR).feed(&audio);
            assert!(got.len() >= 18, "{rate:?} reverse: {}", got.len());
            assert!(got.iter().all(|d| d.direction == Direction::Reverse));
            let decoded: Vec<Timecode> = got
                .iter()
                .map(|d| d.frame.timecode(rate).unwrap())
                .collect();
            let step = i64::from(rate.per_carried_frame());
            assert!(
                decoded.windows(2).all(|w| w[1].add_frames(step) == w[0]),
                "{rate:?}: descending"
            );
        }
    }

    #[test]
    fn a_corrupted_frame_is_rejected() {
        let rate = FrameRate::F25;
        let tcs = frames(Timecode::new(1, 0, 0, 0, rate).unwrap(), 6);
        let mut enc = LtcEncoder::new(SR, 0.5);
        let mut audio = Vec::new();
        for (i, tc) in tcs.iter().enumerate() {
            let mut bits = LtcFrame::of(*tc).bits(rate);
            if i == 3 {
                bits[0] ^= 1; // one flipped bit: the zero count goes odd
            }
            // Encode the raw bits by hand.
            let frame = LtcFrame::from_bits(&LtcFrame::of(*tc).bits(rate)).unwrap();
            if i == 3 {
                encode_raw(&mut enc, &bits, rate, &mut audio);
            } else {
                enc.frame(frame, rate, &mut audio);
            }
        }
        let mut dec = LtcDecoder::new(SR);
        let got = dec.feed(&audio);
        assert!(
            got.iter().all(|d| d.frame.f != 3),
            "frame 3 rejected: {got:?}"
        );
        assert_eq!(dec.health.rejected, 1);
        assert!(
            got.iter().any(|d| d.frame.f == 4),
            "and the stream carries on"
        );
    }

    fn encode_raw(enc: &mut LtcEncoder, bits: &[u8; 80], rate: FrameRate, out: &mut Vec<f32>) {
        let bit_len = enc.sample_rate / (rate.fps() * 80.0);
        for &bit in bits {
            enc.level = -enc.level;
            let mid = enc.cursor + bit_len / 2.0;
            let end = enc.cursor + bit_len;
            let mut flipped = false;
            while (enc.next as f64) < end {
                if bit == 1 && !flipped && enc.next as f64 >= mid {
                    enc.level = -enc.level;
                    flipped = true;
                }
                out.push(enc.level * enc.amplitude);
                enc.next += 1;
            }
            enc.cursor = end;
        }
    }

    /// Generated LTC decodes back identically, and an hour of it is exactly an
    /// hour of samples — no drift.
    /// Frames sent at their times decode back in order, each word
    /// ending where the next frame starts, and a gap after a locate is
    /// silence up to the new frame's time.
    #[test]
    fn ltc_out_is_placed_at_its_time() {
        let rate = FrameRate::F25;
        let start = Timecode::new(2, 0, 0, 0, rate).unwrap();
        let mut sender = LtcSender::new(SR, 0.5);
        let mut out = Vec::new();
        let t0 = 7.25;
        for i in 0..50 {
            sender.frame(start.add_frames(i), t0 + i as f64 / 25.0, &mut out);
        }
        assert_eq!(sender.origin(), Some(t0));
        let got = LtcDecoder::new(SR).feed(&out);
        assert!(got.len() >= 45, "{}", got.len());
        for d in &got {
            let tc = d.frame.timecode(rate).unwrap();
            let end = f64::from(tc.frames() - start.frames() + 1) / 25.0 * SR;
            assert!((d.at as f64 - end).abs() <= 2.0, "{tc}: {} vs {end}", d.at);
        }
        // A locate an hour on, a second later: silence, then the new frame
        // where its time falls.
        let later = start.add_frames(25 * 3600);
        let at = t0 + 50.0 / 25.0 + 1.0;
        let before = out.len();
        sender.frame(later, at, &mut out);
        let silence = out[before..].iter().take_while(|s| **s == 0.0).count();
        assert!((silence as f64 - SR).abs() <= 1.0, "{silence}");
        // Above 30 fps, one word a pair.
        let mut fifty = LtcSender::new(SR, 0.5);
        let mut words = Vec::new();
        let f50 = Timecode::new(0, 0, 1, 0, FrameRate::F50).unwrap();
        for i in 0..20 {
            fifty.frame(f50.add_frames(i), i as f64 / 50.0, &mut words);
        }
        let per_word = SR / 25.0;
        assert!((words.len() as f64 - 10.0 * per_word).abs() <= 1.0);
    }

    #[test]
    fn an_hour_is_generated_without_drift() {
        let rate = FrameRate::F2997Df;
        let mut enc = LtcEncoder::new(8_000.0, 0.5);
        let mut scratch = Vec::new();
        let hour = 17_982 * 6;
        for n in 0..hour {
            scratch.clear();
            enc.frame(
                LtcFrame::of(Timecode::from_frames(n, rate)),
                rate,
                &mut scratch,
            );
        }
        // frames × 1001 / 30000 seconds × 8000 samples.
        let exact = hour * 1001 * 8_000 / 30_000;
        assert!(
            enc.samples().abs_diff(exact) <= 1,
            "{} vs {exact}",
            enc.samples()
        );

        let tcs = frames(Timecode::new(0, 9, 59, 25, rate).unwrap(), 12);
        let got = LtcDecoder::new(SR).feed(&encode(rate, &tcs, SR));
        let decoded: Vec<Timecode> = got
            .iter()
            .map(|d| d.frame.timecode(rate).unwrap())
            .collect();
        let offset = tcs.iter().position(|t| *t == decoded[0]).unwrap();
        assert_eq!(
            decoded,
            tcs[offset..offset + decoded.len()],
            "across minute 10"
        );
    }

    /// A decoded frame reports the time now: one frame on, in the direction
    /// of travel.
    #[test]
    fn now_is_one_frame_on() {
        let rate = FrameRate::F25;
        let tcs = frames(Timecode::new(1, 0, 0, 0, rate).unwrap(), 8);
        let got = LtcDecoder::new(SR).feed(&encode(rate, &tcs, SR));
        let d = got.first().unwrap();
        assert_eq!(
            d.now(rate).unwrap(),
            d.frame.timecode(rate).unwrap().add_frames(1)
        );
        let mut audio = encode(rate, &tcs, SR);
        audio.reverse();
        let back = LtcDecoder::new(SR).feed(&audio);
        let d = back.first().unwrap();
        assert_eq!(
            d.now(rate).unwrap(),
            d.frame.timecode(rate).unwrap().add_frames(-1)
        );
    }

    /// Decoding picks up wherever the audio starts, mid-bit included: a
    /// dangling half-bit is dropped at the next zero.
    #[test]
    fn decoding_locks_from_any_starting_point() {
        let rate = FrameRate::F25;
        let tcs = frames(Timecode::new(1, 0, 0, 0, rate).unwrap(), 12);
        let audio = encode(rate, &tcs, SR);
        for offset in [1, 7, 13, 29, 101, 997, 1234, 1901] {
            let got = LtcDecoder::new(SR).feed(&audio[offset..]);
            // Of twelve frames, at most three are lost: the one it lands in, the
            // one it locks on in, and the last, whose final edge never comes.
            assert!(got.len() >= 9, "from sample {offset}: {} frames", got.len());
        }
    }

    /// Every frame toggles the level an even number of times, so the level
    /// after a frame is the level before it — even at a sample rate so low a
    /// bit's middle falls between samples.
    #[test]
    fn frames_keep_the_polarity() {
        let rate = FrameRate::F25;
        let mut enc = LtcEncoder::new(3_000.0, 0.5);
        let mut out = Vec::new();
        for i in 0..20 {
            let before = enc.level;
            enc.frame(LtcFrame::of(Timecode::from_frames(i, rate)), rate, &mut out);
            assert_eq!(enc.level, before, "frame {i}");
        }
    }

    /// Silence is "no signal"; noise is "signal present but undecodable".
    #[test]
    fn health_tells_no_signal_from_bad_signal() {
        let mut quiet = LtcDecoder::new(SR);
        quiet.feed(&vec![0.0; 48_000]);
        assert!(!quiet.health.undecodable());
        assert_eq!(quiet.health.crossings, 0);
        // A 1 kHz tone: plenty of crossings, no frames.
        let tone: Vec<f32> = (0..48_000)
            .map(|i| (f64::from(i) * 2.0 * std::f64::consts::PI * 1000.0 / SR).sin() as f32)
            .collect();
        let mut noisy = LtcDecoder::new(SR);
        assert!(noisy.feed(&tone).is_empty());
        assert!(noisy.health.undecodable());
    }

    /// 23.976 is laid out as 24 — no drop flag — and only its period differs;
    /// 30 drop-frame sets the drop flag in bit 10 at exactly 30 frames a
    /// second. Each encodes and decodes to the labels it was given.
    #[test]
    fn twenty_three_976_and_thirty_drop_frame_on_the_wire() {
        let film = Timecode::new(1, 2, 3, 4, FrameRate::F23976).unwrap();
        let same = Timecode::new(1, 2, 3, 4, FrameRate::F24).unwrap();
        assert_eq!(
            LtcFrame::of(film).bits(film.rate),
            LtcFrame::of(same).bits(same.rate)
        );
        assert_eq!(LtcFrame::of(film).bits(film.rate)[10], 0, "no drop flag");
        let df = Timecode::new(0, 1, 0, 2, FrameRate::F30Df).unwrap();
        assert_eq!(LtcFrame::of(df).bits(df.rate)[10], 1, "the drop flag");
        for (start, fps) in [
            (
                Timecode::new(0, 0, 59, 10, FrameRate::F23976),
                24_000.0 / 1001.0,
            ),
            (Timecode::new(0, 0, 59, 10, FrameRate::F30Df), 30.0),
        ] {
            let start = start.unwrap();
            let tcs = frames(start, 40);
            let got = LtcDecoder::new(SR).feed(&encode(start.rate, &tcs, SR));
            assert!(got.len() >= 38, "{:?}: {}", start.rate, got.len());
            let decoded: Vec<Timecode> = got
                .iter()
                .map(|d| d.frame.timecode(start.rate).unwrap())
                .collect();
            let offset = tcs.iter().position(|t| *t == decoded[0]).unwrap();
            assert_eq!(
                decoded,
                tcs[offset..offset + decoded.len()],
                "{:?}",
                start.rate
            );
            assert_eq!(got.iter().all(|d| d.frame.drop_frame), start.rate.is_drop());
            // The encoder keeps exact time: the frames take as many samples
            // as they last at the rate, to the sample.
            let audio = encode(start.rate, &tcs, SR);
            let want = 40.0 * SR / fps;
            assert!(
                (audio.len() as f64 - want).abs() <= 1.0,
                "{:?}: {} samples for {want}",
                start.rate,
                audio.len()
            );
        }
    }

    /// The frames as a generator writes them that leaves the polarity bit
    /// alone, or with one bit of one frame flipped.
    fn raw(tcs: &[Timecode], polarity: bool, flip: Option<(usize, usize)>) -> Vec<f32> {
        let mut enc = LtcEncoder::new(SR, 0.5);
        let mut out = Vec::new();
        for (i, tc) in tcs.iter().enumerate() {
            let mut bits = LtcFrame::of(*tc).bits(tc.rate);
            if !polarity {
                bits[polarity_bit(tc.rate)] = 0;
            }
            if let Some((_, bit)) = flip.filter(|(frame, _)| *frame == i) {
                bits[bit] ^= 1;
            }
            encode_raw(&mut enc, &bits, tc.rate, &mut out);
        }
        out
    }

    /// A generator that never sets the polarity bit leaves half its frames
    /// odd. They are read once that is plain, by each following the last.
    #[test]
    fn a_source_without_the_polarity_bit_is_read() {
        for rate in [
            FrameRate::F24,
            FrameRate::F25,
            FrameRate::F2997Df,
            FrameRate::F30,
        ] {
            let tcs = frames(Timecode::new(10, 9, 58, 0, rate).unwrap(), 100);
            for reverse in [false, true] {
                let mut audio = raw(&tcs, false, None);
                if reverse {
                    audio.reverse();
                }
                let got = LtcDecoder::new(SR).feed(&audio);
                assert!(got.len() >= 95, "{rate:?}: {} of 100", got.len());
                let step = if reverse { -1 } else { 1 };
                let tc = |d: &Decoded| d.frame.timecode(rate).unwrap();
                assert!(
                    got[8..]
                        .windows(2)
                        .all(|w| tc(&w[0]).add_frames(step) == tc(&w[1])),
                    "{rate:?}: every frame, in order"
                );
            }
        }
    }

    /// From a source that does set it, a frame that fails it is still
    /// refused, wherever the wrong bit is.
    #[test]
    fn a_protected_source_stays_protected() {
        let tcs = frames(Timecode::new(1, 0, 0, 0, FrameRate::F25).unwrap(), 60);
        for bit in [4, 16, 60] {
            let mut dec = LtcDecoder::new(SR);
            let got = dec.feed(&raw(&tcs, true, Some((40, bit))));
            assert_eq!(dec.health.rejected, 1, "bit {bit}");
            assert_eq!(got.len(), 58);
        }
    }

    /// The hiss of an input with nothing plugged in is no signal, not a bad
    /// one; LTC well below line level, over the same hiss, is read.
    #[test]
    fn hiss_is_not_a_signal() {
        let mut seed = 1_u32;
        let mut hiss = |peak: f32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((seed >> 8) as f32 / (1 << 24) as f32 - 0.5) * 2.0 * peak
        };
        let idle: Vec<f32> = (0..48_000).map(|_| hiss(0.000_3)).collect();
        let mut dec = LtcDecoder::new(SR);
        assert!(dec.feed(&idle).is_empty());
        assert!(!dec.health.undecodable(), "{:?}", dec.health);
        let tcs = frames(Timecode::new(1, 0, 0, 0, FrameRate::F25).unwrap(), 30);
        let quiet: Vec<f32> = encode(FrameRate::F25, &tcs, SR)
            .iter()
            .map(|s| s * 0.02 + hiss(0.000_3))
            .collect();
        assert!(LtcDecoder::new(SR).feed(&quiet).len() >= 28);
    }
}
