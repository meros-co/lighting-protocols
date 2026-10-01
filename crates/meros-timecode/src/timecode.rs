// SPDX-License-Identifier: Apache-2.0
//! Frame-exact SMPTE timecode (ST 12-1).

use std::fmt;

/// A SMPTE frame rate.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum FrameRate {
    /// 24 fps — film.
    F24,
    /// 25 fps — PAL.
    F25,
    /// 29.97 fps drop-frame — NTSC, labels matching the wall clock.
    F2997Df,
    /// 29.97 fps non-drop — NTSC, labels drifting 3.6 s an hour behind.
    F2997Nd,
    /// 30 fps.
    F30,
}

impl FrameRate {
    /// Every rate.
    pub const ALL: [Self; 5] = [
        Self::F24,
        Self::F25,
        Self::F2997Df,
        Self::F2997Nd,
        Self::F30,
    ];

    /// Frames per labelled second: 24, 25 or 30.
    #[must_use]
    pub fn nominal(self) -> u32 {
        match self {
            Self::F24 => 24,
            Self::F25 => 25,
            Self::F2997Df | Self::F2997Nd | Self::F30 => 30,
        }
    }

    /// Whether labels skip frames 00 and 01 in most minutes.
    #[must_use]
    pub fn is_drop(self) -> bool {
        self == Self::F2997Df
    }

    /// The real rate as an exact fraction, frames per second.
    #[must_use]
    pub fn ratio(self) -> (u64, u64) {
        match self {
            Self::F24 => (24, 1),
            Self::F25 => (25, 1),
            Self::F2997Df | Self::F2997Nd => (30_000, 1001),
            Self::F30 => (30, 1),
        }
    }

    /// The real rate, frames per second.
    #[must_use]
    pub fn fps(self) -> f64 {
        let (n, d) = self.ratio();
        #[allow(clippy::cast_precision_loss)]
        let fps = n as f64 / d as f64;
        fps
    }

    /// Frames in a labelled day, 00:00:00:00 to 23:59:59:last.
    #[must_use]
    pub fn frames_per_day(self) -> u32 {
        if self.is_drop() {
            FRAMES_PER_10_MIN_DF * 6 * 24
        } else {
            self.nominal() * 86_400
        }
    }
}

const FRAMES_PER_10_MIN_DF: u32 = 17_982;
const FRAMES_PER_MIN_DF: u32 = 1_798;

/// A timecode label at a rate.
///
/// **Frame-exact, never a float** (14 §1): 29.97 drop-frame is not
/// representable in decimal seconds without accumulating error over an hour.
/// Ordering is by label within a rate.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct Timecode {
    /// Hours, 0–23.
    pub h: u8,
    /// Minutes, 0–59.
    pub m: u8,
    /// Seconds, 0–59.
    pub s: u8,
    /// Frames, below the rate's nominal count.
    pub f: u8,
    /// The rate.
    pub rate: FrameRate,
}

/// Why a timecode was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimecodeError {
    /// A field is out of range for the rate.
    OutOfRange,
    /// A drop-frame label that does not exist: frames 00 and 01 of a minute
    /// not divisible by ten.
    Dropped,
    /// Not `hh:mm:ss:ff`.
    Syntax,
}

impl Timecode {
    /// A timecode, checked.
    ///
    /// # Errors
    /// [`TimecodeError::OutOfRange`] or [`TimecodeError::Dropped`].
    pub fn new(h: u8, m: u8, s: u8, f: u8, rate: FrameRate) -> Result<Self, TimecodeError> {
        if h > 23 || m > 59 || s > 59 || u32::from(f) >= rate.nominal() {
            return Err(TimecodeError::OutOfRange);
        }
        if rate.is_drop() && s == 0 && f < 2 && !m.is_multiple_of(10) {
            return Err(TimecodeError::Dropped);
        }
        Ok(Self { h, m, s, f, rate })
    }

    /// Frames since 00:00:00:00, counting only frames that exist.
    ///
    /// Drop-frame is the normative formula: 30 fps labels, less two frames for
    /// every minute not divisible by ten.
    #[must_use]
    pub fn frames(self) -> u32 {
        let nominal = self.rate.nominal();
        let minutes = u32::from(self.h) * 60 + u32::from(self.m);
        let labels = (minutes * 60 + u32::from(self.s)) * nominal + u32::from(self.f);
        if self.rate.is_drop() {
            labels - 2 * (minutes - minutes / 10)
        } else {
            labels
        }
    }

    /// The label `frames` after 00:00:00:00, wrapping at 24 hours.
    #[must_use]
    pub fn from_frames(frames: u64, rate: FrameRate) -> Self {
        let day = u64::from(rate.frames_per_day());
        let mut n = u32::try_from(frames % day).unwrap_or(0);
        if rate.is_drop() {
            // Put the dropped labels back, then read it as 30 fps.
            let tens = n / FRAMES_PER_10_MIN_DF;
            let rest = n % FRAMES_PER_10_MIN_DF;
            n += 18 * tens;
            if rest > 1 {
                n += 2 * ((rest - 2) / FRAMES_PER_MIN_DF);
            }
        }
        let nominal = rate.nominal();
        let f = n % nominal;
        let secs = n / nominal;
        let byte = |v: u32| u8::try_from(v).unwrap_or(0);
        Self {
            h: byte(secs / 3600 % 24),
            m: byte(secs / 60 % 60),
            s: byte(secs % 60),
            f: byte(f),
            rate,
        }
    }

    /// Real seconds since 00:00:00:00.
    #[must_use]
    pub fn seconds(self) -> f64 {
        let (n, d) = self.rate.ratio();
        #[allow(clippy::cast_precision_loss)]
        let s = f64::from(self.frames()) * d as f64 / n as f64;
        s
    }

    /// This label moved by `delta` frames, wrapping at 24 hours.
    #[must_use]
    pub fn add_frames(self, delta: i64) -> Self {
        let day = i64::from(self.rate.frames_per_day());
        let n = (i64::from(self.frames()) + delta).rem_euclid(day);
        Self::from_frames(u64::try_from(n).unwrap_or(0), self.rate)
    }

    /// The same instant at another rate (14 §10): **exact** when the rates are
    /// an integer ratio of each other, the nearest frame otherwise.
    #[must_use]
    pub fn convert(self, to: FrameRate) -> Self {
        let (fn_, fd) = self.rate.ratio();
        let (tn, td) = to.ratio();
        // frames × (to fps / from fps), rounded to nearest.
        let num = u128::from(self.frames()) * u128::from(tn) * u128::from(fd);
        let den = u128::from(td) * u128::from(fn_);
        let frames = (num + den / 2) / den;
        Self::from_frames(u64::try_from(frames).unwrap_or(0), to)
    }

    /// Parse `hh:mm:ss:ff` (or `hh:mm:ss;ff`, as drop-frame is written).
    ///
    /// # Errors
    /// [`TimecodeError::Syntax`], or as [`Self::new`].
    pub fn parse(text: &str, rate: FrameRate) -> Result<Self, TimecodeError> {
        let fields: Vec<&str> = text.split([':', ';', '.']).collect();
        let [hours, minutes, seconds, frames] = fields.as_slice() else {
            return Err(TimecodeError::Syntax);
        };
        let field = |x: &str| x.parse::<u8>().map_err(|_| TimecodeError::Syntax);
        Self::new(
            field(hours)?,
            field(minutes)?,
            field(seconds)?,
            field(frames)?,
            rate,
        )
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sep = if self.rate.is_drop() { ';' } else { ':' };
        write!(
            f,
            "{:02}:{:02}:{:02}{sep}{:02}",
            self.h, self.m, self.s, self.f
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::float_cmp)]
mod tests {
    use super::*;

    /// Every frame of an hour round-trips at 29.97 DF, minute 10 included —
    /// the standard place implementations go wrong.
    #[test]
    fn ph_tc_001_drop_frame_exact() {
        let rate = FrameRate::F2997Df;
        let hour = 17_982 * 6;
        let mut previous: Option<Timecode> = None;
        for n in 0..hour {
            let tc = Timecode::from_frames(u64::from(n), rate);
            assert_eq!(tc.frames(), n, "{tc}");
            assert!(
                Timecode::new(tc.h, tc.m, tc.s, tc.f, rate).is_ok(),
                "{tc} exists"
            );
            if let Some(p) = previous {
                assert!(tc > p, "labels increase: {p} then {tc}");
            }
            previous = Some(tc);
        }
        let tc = |m, s, f| Timecode::new(0, m, s, f, rate).unwrap();
        assert_eq!(
            tc(0, 59, 29).add_frames(1),
            tc(1, 0, 2),
            "minute 1 drops 00 and 01"
        );
        assert_eq!(
            tc(9, 59, 29).add_frames(1),
            tc(10, 0, 0),
            "minute 10 does not"
        );
        assert_eq!(tc(10, 0, 0).frames(), 17_982);
        assert_eq!(Timecode::new(0, 1, 0, 0, rate), Err(TimecodeError::Dropped));
        assert_eq!(Timecode::new(0, 1, 0, 1, rate), Err(TimecodeError::Dropped));
        assert!(Timecode::new(0, 1, 1, 0, rate).is_ok());
        assert_eq!(
            Timecode::from_frames(u64::from(hour), rate),
            Timecode::new(1, 0, 0, 0, rate).unwrap()
        );
        // An hour of drop-frame labels is an hour of wall clock, to 3.6 ms.
        let one_hour = Timecode::new(1, 0, 0, 0, rate).unwrap().seconds();
        assert!((one_hour - 3600.0).abs() < 0.004, "{one_hour}");
    }

    #[test]
    fn non_drop_rates_are_linear() {
        for rate in [
            FrameRate::F24,
            FrameRate::F25,
            FrameRate::F2997Nd,
            FrameRate::F30,
        ] {
            let tc = Timecode::new(1, 2, 3, 4, rate).unwrap();
            let n = rate.nominal();
            assert_eq!(tc.frames(), ((60 + 2) * 60 + 3) * n + 4);
            assert_eq!(Timecode::from_frames(u64::from(tc.frames()), rate), tc);
        }
        assert!(Timecode::new(0, 0, 0, 24, FrameRate::F24).is_err());
        assert!(Timecode::new(24, 0, 0, 0, FrameRate::F25).is_err());
        // 29.97 non-drop runs 3.6 s an hour slow against its labels.
        let nd = Timecode::new(1, 0, 0, 0, FrameRate::F2997Nd)
            .unwrap()
            .seconds();
        assert!((nd - 3603.6).abs() < 1e-9, "{nd}");
    }

    #[test]
    fn wrapping_formatting_and_parsing() {
        let r = FrameRate::F25;
        let late = Timecode::new(23, 59, 59, 24, r).unwrap();
        assert_eq!(
            late.add_frames(1),
            Timecode::new(0, 0, 0, 0, r).unwrap(),
            "wraps at 24 h"
        );
        assert_eq!(Timecode::new(0, 0, 0, 0, r).unwrap().add_frames(-1), late);
        assert_eq!(late.to_string(), "23:59:59:24");
        let df = Timecode::new(1, 2, 3, 4, FrameRate::F2997Df).unwrap();
        assert_eq!(df.to_string(), "01:02:03;04");
        assert_eq!(Timecode::parse("01:02:03;04", FrameRate::F2997Df), Ok(df));
        assert_eq!(Timecode::parse("01:02:03", r), Err(TimecodeError::Syntax));
        assert_eq!(
            Timecode::parse("01:02:03:xx", r),
            Err(TimecodeError::Syntax)
        );
        assert_eq!(
            Timecode::parse("01:01:00;00", FrameRate::F2997Df),
            Err(TimecodeError::Dropped)
        );
    }

    /// Integer-ratio pairs convert exactly; others to the nearest frame.
    #[test]
    fn conversion_between_rates() {
        // One frame at 25 fps is 0.96 of a frame at 24: the nearest is 1.
        let one = Timecode::new(0, 0, 0, 1, FrameRate::F25).unwrap();
        assert_eq!(one.convert(FrameRate::F24).frames(), 1);
        let t = Timecode::new(0, 10, 0, 0, FrameRate::F25).unwrap();
        assert_eq!(
            t.convert(FrameRate::F24),
            Timecode::new(0, 10, 0, 0, FrameRate::F24).unwrap()
        );
        assert_eq!(
            t.convert(FrameRate::F30),
            Timecode::new(0, 10, 0, 0, FrameRate::F30).unwrap()
        );
        // DF labels track the wall clock: ten minutes is ten minutes.
        assert_eq!(t.convert(FrameRate::F2997Df).seconds().round(), 600.0);
        let back = t.convert(FrameRate::F2997Df).convert(FrameRate::F25);
        assert!((i64::from(back.frames()) - i64::from(t.frames())).abs() <= 1);
        // Non-drop 29.97 labels drift from wall time; conversion follows real time.
        let nd = t.convert(FrameRate::F2997Nd);
        assert!((nd.seconds() - 600.0).abs() < 0.04, "{}", nd.seconds());
        assert_ne!(nd.m, 10, "the labels drift");
    }
}
