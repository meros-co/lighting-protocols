// SPDX-License-Identifier: AGPL-3.0-only
//! Frame-exact SMPTE timecode (ST 12-1).
//!
//! Eleven rates: 23.976, 24, 25, 29.97 drop-frame and non-drop, 30
//! non-drop and drop-frame, 50, 59.94 drop-frame and non-drop, and 60.
//! Drop-frame at 59.94 drops four labels a minute where 29.97 and 30 drop
//! two, on the same minutes.
//!
//! **Rates above 30 travel at half rate.** LTC and MTC count frames to 29 at
//! most, so 50, 59.94 and 60 go out as 25, 29.97 and 30, one word for each
//! pair of frames: [`FrameRate::carried`] and [`Timecode::carried`].

use std::fmt;

/// A SMPTE frame rate.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum FrameRate {
    /// 23.976 fps — film for NTSC video: 24 labels a second, running 0.1%
    /// slow, never dropping.
    F23976,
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
    /// 30 fps drop-frame: 29.97's drop-frame labels at exactly 30 frames a
    /// second, so the labels run 3.6 s an hour ahead of the clock.
    F30Df,
    /// 50 fps — PAL high frame rate.
    F50,
    /// 59.94 fps drop-frame: labels matching the wall clock, four dropped a
    /// minute.
    F5994Df,
    /// 59.94 fps non-drop.
    F5994Nd,
    /// 60 fps.
    F60,
}

impl FrameRate {
    /// Every rate.
    pub const ALL: [Self; 11] = [
        Self::F23976,
        Self::F24,
        Self::F25,
        Self::F2997Df,
        Self::F2997Nd,
        Self::F30,
        Self::F30Df,
        Self::F50,
        Self::F5994Df,
        Self::F5994Nd,
        Self::F60,
    ];

    /// Frames per labeled second: 24, 25, 30, 50 or 60.
    #[must_use]
    pub fn nominal(self) -> u32 {
        match self {
            Self::F23976 | Self::F24 => 24,
            Self::F25 => 25,
            Self::F2997Df | Self::F2997Nd | Self::F30 | Self::F30Df => 30,
            Self::F50 => 50,
            Self::F5994Df | Self::F5994Nd | Self::F60 => 60,
        }
    }

    /// Whether labels skip the first frames of most minutes: 00 and 01 at
    /// 29.97 and 30, 00 to 03 at 59.94.
    #[must_use]
    pub fn is_drop(self) -> bool {
        matches!(self, Self::F2997Df | Self::F30Df | Self::F5994Df)
    }

    /// Labels dropped at the start of each minute not divisible by ten.
    fn dropped(self) -> u32 {
        if self.is_drop() {
            self.nominal() / 15
        } else {
            0
        }
    }

    /// Frames that exist in a minute not divisible by ten.
    fn frames_per_minute(self) -> u32 {
        self.nominal() * 60 - self.dropped()
    }

    /// Frames that exist in ten minutes.
    fn frames_per_10_minutes(self) -> u32 {
        self.nominal() * 600 - 9 * self.dropped()
    }

    /// The real rate as an exact fraction, frames per second.
    #[must_use]
    pub fn ratio(self) -> (u64, u64) {
        match self {
            Self::F23976 => (24_000, 1001),
            Self::F24 => (24, 1),
            Self::F25 => (25, 1),
            Self::F2997Df | Self::F2997Nd => (30_000, 1001),
            Self::F30 | Self::F30Df => (30, 1),
            Self::F50 => (50, 1),
            Self::F5994Df | Self::F5994Nd => (60_000, 1001),
            Self::F60 => (60, 1),
        }
    }

    /// The rate LTC and MTC carry this one at: itself up to 30, half above —
    /// 50 as 25, 59.94 as 29.97 and 60 as 30, one word per pair of frames.
    #[must_use]
    pub fn carried(self) -> Self {
        match self {
            Self::F50 => Self::F25,
            Self::F5994Df => Self::F2997Df,
            Self::F5994Nd => Self::F2997Nd,
            Self::F60 => Self::F30,
            other => other,
        }
    }

    /// Frames of this rate in one frame of [`Self::carried`]: 2 above 30,
    /// else 1.
    #[must_use]
    pub fn per_carried_frame(self) -> u32 {
        self.nominal() / self.carried().nominal()
    }

    /// The real rate, frames per second.
    #[must_use]
    pub fn fps(self) -> f64 {
        let (n, d) = self.ratio();
        #[allow(clippy::cast_precision_loss)]
        let fps = n as f64 / d as f64;
        fps
    }

    /// Frames in a labeled day, 00:00:00:00 to 23:59:59:last.
    #[must_use]
    pub fn frames_per_day(self) -> u32 {
        self.frames_per_10_minutes() * 6 * 24
    }
}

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
    /// A drop-frame label that does not exist: frames 00 and 01 (00 to 03 at
    /// 59.94) of a minute not divisible by ten.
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
        if s == 0 && u32::from(f) < rate.dropped() && !m.is_multiple_of(10) {
            return Err(TimecodeError::Dropped);
        }
        Ok(Self { h, m, s, f, rate })
    }

    /// Frames since 00:00:00:00, counting only frames that exist.
    ///
    /// Drop-frame is the normative formula: labels at the nominal rate, less
    /// the dropped ones — two at 29.97, four at 59.94 — for every minute not
    /// divisible by ten.
    #[must_use]
    pub fn frames(self) -> u32 {
        let nominal = self.rate.nominal();
        let minutes = u32::from(self.h) * 60 + u32::from(self.m);
        let labels = (minutes * 60 + u32::from(self.s)) * nominal + u32::from(self.f);
        labels - self.rate.dropped() * (minutes - minutes / 10)
    }

    /// The label `frames` after 00:00:00:00, wrapping at 24 hours.
    #[must_use]
    pub fn from_frames(frames: u64, rate: FrameRate) -> Self {
        let day = u64::from(rate.frames_per_day());
        let mut n = u32::try_from(frames % day).unwrap_or(0);
        let dropped = rate.dropped();
        if dropped > 0 {
            // Put the dropped labels back, then read it at the nominal rate.
            let tens = n / rate.frames_per_10_minutes();
            let rest = n % rate.frames_per_10_minutes();
            n += 9 * dropped * tens;
            if rest >= dropped {
                n += dropped * ((rest - dropped) / rate.frames_per_minute());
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

    /// The label LTC and MTC carry for this one, at [`FrameRate::carried`]:
    /// itself up to 30 fps; above, the pair it falls in.
    #[must_use]
    pub fn carried(self) -> Self {
        let per = self.rate.per_carried_frame();
        Self {
            f: u8::try_from(u32::from(self.f) / per).unwrap_or(0),
            rate: self.rate.carried(),
            ..self
        }
    }

    /// The label at `rate` that a carried label stands for: the first frame
    /// of its pair above 30 fps.
    ///
    /// # Errors
    /// As [`Self::new`].
    pub fn uncarried(h: u8, m: u8, s: u8, f: u8, rate: FrameRate) -> Result<Self, TimecodeError> {
        let per = rate.per_carried_frame();
        let f = u8::try_from(u32::from(f) * per).map_err(|_| TimecodeError::OutOfRange)?;
        Self::new(h, m, s, f, rate)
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

    /// 59.94 drop-frame: every frame of an hour round-trips; minutes not
    /// divisible by ten drop 00 to 03; an hour of labels is an hour of wall
    /// clock.
    #[test]
    fn drop_frame_at_59_94() {
        let rate = FrameRate::F5994Df;
        let hour = 35_964 * 6;
        assert_eq!(rate.frames_per_day(), hour * 24);
        let mut previous: Option<Timecode> = None;
        for n in 0..hour {
            let tc = Timecode::from_frames(u64::from(n), rate);
            assert_eq!(tc.frames(), n, "{tc}");
            assert!(Timecode::new(tc.h, tc.m, tc.s, tc.f, rate).is_ok(), "{tc}");
            if let Some(p) = previous {
                assert!(tc > p, "{p} then {tc}");
            }
            previous = Some(tc);
        }
        let tc = |m, s, f| Timecode::new(0, m, s, f, rate).unwrap();
        assert_eq!(tc(0, 59, 59).add_frames(1), tc(1, 0, 4), "drops 00–03");
        assert_eq!(
            tc(9, 59, 59).add_frames(1),
            tc(10, 0, 0),
            "minute 10 does not"
        );
        assert_eq!(tc(10, 0, 0).frames(), 35_964);
        for f in 0..4 {
            assert_eq!(Timecode::new(0, 1, 0, f, rate), Err(TimecodeError::Dropped));
        }
        assert!(Timecode::new(0, 1, 0, 4, rate).is_ok());
        assert!(Timecode::new(0, 0, 0, 60, rate).is_err());
        let one_hour = Timecode::new(1, 0, 0, 0, rate).unwrap().seconds();
        assert!((one_hour - 3600.0).abs() < 0.004, "{one_hour}");
        assert_eq!(
            Timecode::new(1, 2, 3, 4, rate).unwrap().to_string(),
            "01:02:03;04"
        );
    }

    /// Above 30 fps a label is carried as the pair it falls in, and comes
    /// back as the pair's first frame; up to 30 it is carried as itself.
    #[test]
    fn rates_above_30_are_carried_in_pairs() {
        assert_eq!(FrameRate::F50.carried(), FrameRate::F25);
        assert_eq!(FrameRate::F5994Df.carried(), FrameRate::F2997Df);
        assert_eq!(FrameRate::F5994Nd.carried(), FrameRate::F2997Nd);
        assert_eq!(FrameRate::F60.carried(), FrameRate::F30);
        for rate in FrameRate::ALL {
            let per = rate.per_carried_frame();
            assert_eq!(per, if rate.nominal() > 30 { 2 } else { 1 }, "{rate:?}");
            assert_eq!(
                rate.carried().ratio().0 * u64::from(per) * rate.ratio().1,
                rate.ratio().0 * rate.carried().ratio().1,
                "{rate:?}: exactly half"
            );
        }
        let odd = Timecode::new(10, 20, 30, 49, FrameRate::F50).unwrap();
        let pair = odd.carried();
        assert_eq!(pair, Timecode::new(10, 20, 30, 24, FrameRate::F25).unwrap());
        assert_eq!(
            Timecode::uncarried(pair.h, pair.m, pair.s, pair.f, FrameRate::F50),
            Timecode::new(10, 20, 30, 48, FrameRate::F50)
        );
        // The carried label is the same instant, to within the pair.
        assert!((odd.seconds() - pair.seconds()).abs() < 1.0 / 25.0);
        // Drop-frame pairs line up: 59.94's dropped 00–03 are 29.97's 00–01.
        let df = Timecode::new(0, 1, 0, 4, FrameRate::F5994Df).unwrap();
        assert_eq!(
            df.carried(),
            Timecode::new(0, 1, 0, 2, FrameRate::F2997Df).unwrap()
        );
        let at_23976 = Timecode::new(1, 0, 0, 23, FrameRate::F23976).unwrap();
        assert_eq!(at_23976.carried(), at_23976);
        assert_eq!(
            Timecode::uncarried(0, 0, 0, 30, FrameRate::F60),
            Err(TimecodeError::OutOfRange),
            "a carried frame is below 30"
        );
    }

    /// 23.976: every frame of an hour round-trips, its labels advancing
    /// exactly as 24's do, while an hour of them takes 3.6 s longer.
    #[test]
    fn twenty_three_976_labels_like_24_and_runs_slower() {
        let (slow, film) = (FrameRate::F23976, FrameRate::F24);
        let hour = 24 * 3600;
        for n in 0..hour {
            let tc = Timecode::from_frames(u64::from(n), slow);
            assert_eq!(tc.frames(), n, "{tc}");
            let at_24 = Timecode::from_frames(u64::from(n), film);
            assert_eq!(
                (tc.h, tc.m, tc.s, tc.f),
                (at_24.h, at_24.m, at_24.s, at_24.f)
            );
        }
        let tc = |m, s, f| Timecode::new(0, m, s, f, slow).unwrap();
        assert_eq!(tc(0, 59, 23).add_frames(1), tc(1, 0, 0), "nothing dropped");
        assert!(!slow.is_drop());
        let one_hour = |rate| Timecode::new(1, 0, 0, 0, rate).unwrap().seconds();
        assert!((one_hour(film) - 3600.0).abs() < 1e-9);
        assert!((one_hour(slow) - one_hour(film) - 3.6).abs() < 1e-9);
        let t = Timecode::new(1, 2, 3, 4, slow).unwrap();
        assert_eq!(t.to_string(), "01:02:03:04");
        assert_eq!(Timecode::parse("01:02:03:04", slow), Ok(t));
    }

    /// 30 drop-frame: 29.97's labels, dropped on the same minutes, at exactly
    /// 30 frames a second.
    #[test]
    fn thirty_drop_frame() {
        let rate = FrameRate::F30Df;
        let hour = 17_982 * 6;
        assert_eq!(rate.frames_per_day(), hour * 24);
        let mut previous: Option<Timecode> = None;
        for n in 0..hour {
            let tc = Timecode::from_frames(u64::from(n), rate);
            assert_eq!(tc.frames(), n, "{tc}");
            assert!(Timecode::new(tc.h, tc.m, tc.s, tc.f, rate).is_ok(), "{tc}");
            let df = Timecode::from_frames(u64::from(n), FrameRate::F2997Df);
            assert_eq!((tc.h, tc.m, tc.s, tc.f), (df.h, df.m, df.s, df.f));
            if let Some(p) = previous {
                assert!(tc > p, "{p} then {tc}");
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
        assert_eq!(Timecode::new(0, 1, 0, 1, rate), Err(TimecodeError::Dropped));
        assert_eq!(tc(1, 0, 2).to_string(), "00:01:00;02");
        assert_eq!(Timecode::parse("00:01:00;02", rate), Ok(tc(1, 0, 2)));
        assert!(rate.is_drop() && rate.fps().to_bits() == 30.0_f64.to_bits());
        // An hour of labels is 107 892 frames, at exactly 30 a second.
        let one_hour = Timecode::new(1, 0, 0, 0, rate).unwrap().seconds();
        assert!((one_hour - 3596.4).abs() < 1e-9, "{one_hour}");
    }

    #[test]
    fn non_drop_rates_are_linear() {
        for rate in [
            FrameRate::F23976,
            FrameRate::F24,
            FrameRate::F25,
            FrameRate::F2997Nd,
            FrameRate::F30,
            FrameRate::F50,
            FrameRate::F5994Nd,
            FrameRate::F60,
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
        // So do 23.976 and 59.94 non-drop.
        for rate in [FrameRate::F23976, FrameRate::F5994Nd] {
            let s = Timecode::new(1, 0, 0, 0, rate).unwrap().seconds();
            assert!((s - 3603.6).abs() < 1e-9, "{rate:?}: {s}");
        }
        assert!(Timecode::new(0, 0, 0, 49, FrameRate::F50).is_ok());
        assert!(Timecode::new(0, 0, 0, 50, FrameRate::F50).is_err());
        assert!(Timecode::new(0, 0, 0, 59, FrameRate::F60).is_ok());
        assert!(Timecode::new(0, 0, 0, 24, FrameRate::F23976).is_err());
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
        // Double rates are exact both ways.
        assert_eq!(
            t.convert(FrameRate::F50),
            Timecode::new(0, 10, 0, 0, FrameRate::F50).unwrap()
        );
        let sixty = Timecode::new(1, 2, 3, 58, FrameRate::F60).unwrap();
        assert_eq!(
            sixty.convert(FrameRate::F30),
            Timecode::new(1, 2, 3, 29, FrameRate::F30).unwrap()
        );
        let df = Timecode::new(0, 10, 0, 0, FrameRate::F2997Df).unwrap();
        assert_eq!(
            df.convert(FrameRate::F5994Df),
            Timecode::new(0, 10, 0, 0, FrameRate::F5994Df).unwrap()
        );
        // 23.976 and 24 share labels but not time.
        let film = Timecode::new(0, 10, 0, 0, FrameRate::F23976).unwrap();
        assert!((film.seconds() - 600.6).abs() < 1e-9);
    }
}
