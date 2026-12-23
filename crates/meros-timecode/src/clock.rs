// SPDX-License-Identifier: MIT
//! MIDI beat clock: `F8` 24 times a quarter note, `FA` start, `FB` continue,
//! `FC` stop, and `F2` song position in sixteenth notes.
//!
//! Tempo is the mean interval over the last beat of clocks. That filters the
//! jitter every USB MIDI path adds to individual clocks, and still follows a
//! genuine tempo change within one beat. A pause is not an interval: when
//! clocks stop and come back, the tempo is measured again from there.

/// Clocks per quarter note.
pub const PPQN: u32 = 24;

/// A silence of this many mean intervals is a pause, not a slower tempo.
const PAUSE_INTERVALS: f64 = 4.0;

/// The longest interval between two clocks, in seconds: 5 BPM.
const LONGEST_INTERVAL: f64 = 0.5;

/// What a byte did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClockEvent {
    /// A clock tick; `beat` is true on the first clock of a beat.
    Tick {
        /// Starts a beat.
        beat: bool,
    },
    /// Start from the top.
    Start,
    /// Continue from the current position.
    Continue,
    /// Stop.
    Stop,
    /// Song position moved, in clocks from the top.
    Position(u64),
}

/// Follows a MIDI clock stream.
#[derive(Clone, Debug, Default)]
pub struct MidiClock {
    last: Option<f64>,
    intervals: Vec<f64>,
    running: bool,
    position: u64,
    spp: Option<(u8, Option<u8>)>,
}

impl MidiClock {
    /// A follower.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a byte received at `t` seconds.
    pub fn feed(&mut self, byte: u8, t: f64) -> Option<ClockEvent> {
        match byte {
            0xF8 => {
                if let Some(prev) = self.last {
                    let interval = t - prev;
                    let longest = self.mean().map_or(LONGEST_INTERVAL, |mean| {
                        (mean * PAUSE_INTERVALS).min(LONGEST_INTERVAL)
                    });
                    if interval > longest {
                        self.intervals.clear();
                    } else {
                        self.intervals.push(interval);
                        let excess = self.intervals.len().saturating_sub(PPQN as usize);
                        self.intervals.drain(..excess);
                    }
                }
                self.last = Some(t);
                if !self.running {
                    return None;
                }
                let beat = self.position.is_multiple_of(u64::from(PPQN));
                self.position += 1;
                Some(ClockEvent::Tick { beat })
            }
            0xFA => {
                self.running = true;
                self.position = 0;
                Some(ClockEvent::Start)
            }
            0xFB => {
                self.running = true;
                Some(ClockEvent::Continue)
            }
            0xFC => {
                self.running = false;
                Some(ClockEvent::Stop)
            }
            0xF2 => {
                self.spp = Some((0, None));
                None
            }
            b if b < 0x80 => match self.spp {
                Some((_, None)) => {
                    self.spp = Some((b, Some(0)));
                    None
                }
                Some((lsb, Some(_))) => {
                    self.spp = None;
                    // Sixteenth notes: six clocks each.
                    self.position = (u64::from(lsb) | u64::from(b) << 7) * 6;
                    Some(ClockEvent::Position(self.position))
                }
                None => None,
            },
            _ => {
                if byte & 0x80 != 0 && byte < 0xF8 {
                    self.spp = None;
                }
                None
            }
        }
    }

    /// The mean interval, once a few clocks have arrived.
    fn mean(&self) -> Option<f64> {
        if self.intervals.len() < 4 {
            return None;
        }
        #[allow(clippy::cast_precision_loss)]
        let mean = self.intervals.iter().sum::<f64>() / self.intervals.len() as f64;
        (mean > 0.0).then_some(mean)
    }

    /// Beats per second, once a few clocks have arrived: at first, and again
    /// after a pause.
    #[must_use]
    pub fn hz(&self) -> Option<f64> {
        self.mean().map(|mean| 1.0 / (mean * f64::from(PPQN)))
    }

    /// Beats per minute.
    #[must_use]
    pub fn bpm(&self) -> Option<f64> {
        self.hz().map(|h| h * 60.0)
    }

    /// Whether the transport is running.
    #[must_use]
    pub fn running(&self) -> bool {
        self.running
    }

    /// Position in beats from the top.
    #[must_use]
    pub fn beats(&self) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let b = self.position as f64 / f64::from(PPQN);
        b
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::float_cmp)]
mod tests {
    use super::*;

    fn clocks(c: &mut MidiClock, bpm: f64, from: f64, n: u32, jitter: f64) -> f64 {
        let dt = 60.0 / bpm / f64::from(PPQN);
        let mut t = from;
        for i in 0..n {
            let j = if i % 2 == 0 { jitter } else { -jitter };
            c.feed(0xF8, t + j);
            t += dt;
        }
        t
    }

    /// Tempo follows the clock; jitter is filtered, a genuine change followed
    /// within a beat.
    #[test]
    fn tempo_is_filtered_and_followed() {
        let mut c = MidiClock::new();
        assert_eq!(c.bpm(), None);
        let t = clocks(&mut c, 120.0, 0.0, 48, 0.002);
        let bpm = c.bpm().unwrap();
        assert!(
            (bpm - 120.0).abs() < 1.0,
            "{bpm}: ±2 ms jitter on 21 ms clocks"
        );
        clocks(&mut c, 140.0, t, 25, 0.0);
        assert!(
            (c.bpm().unwrap() - 140.0).abs() < 0.5,
            "followed within a beat"
        );
    }

    #[test]
    fn transport_and_song_position() {
        let mut c = MidiClock::new();
        assert_eq!(c.feed(0xF8, 0.0), None, "no ticks before start");
        assert_eq!(c.feed(0xFA, 0.0), Some(ClockEvent::Start));
        assert_eq!(c.feed(0xF8, 0.0), Some(ClockEvent::Tick { beat: true }));
        assert_eq!(c.feed(0xF8, 0.02), Some(ClockEvent::Tick { beat: false }));
        assert_eq!(c.feed(0xFC, 0.03), Some(ClockEvent::Stop));
        assert!(!c.running());
        // Song position 16 sixteenths = 4 beats.
        assert_eq!(c.feed(0xF2, 0.0), None);
        assert_eq!(c.feed(16, 0.0), None);
        assert_eq!(c.feed(0, 0.0), Some(ClockEvent::Position(96)));
        assert_eq!(c.beats(), 4.0);
        assert_eq!(c.feed(0xFB, 0.0), Some(ClockEvent::Continue));
        assert_eq!(
            c.feed(0xF8, 0.0),
            Some(ClockEvent::Tick { beat: true }),
            "on the beat"
        );
    }

    /// Clocks that stop and come back give the tempo they come back at: the
    /// pause is not an interval between two clocks.
    #[test]
    fn a_pause_is_not_a_tempo() {
        for pause in [0.3, 10.0] {
            let mut c = MidiClock::new();
            let t = clocks(&mut c, 120.0, 0.0, 48, 0.0);
            let t = clocks(&mut c, 90.0, t + pause, 1, 0.0);
            assert_eq!(c.bpm(), None, "not known again yet");
            clocks(&mut c, 90.0, t, 6, 0.0);
            let bpm = c.bpm().unwrap();
            assert!((bpm - 90.0).abs() < 0.1, "after {pause} s: {bpm}");
        }
    }
}
