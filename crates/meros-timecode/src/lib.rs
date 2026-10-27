// SPDX-License-Identifier: AGPL-3.0-only
//! **SMPTE timecode, LTC, MIDI Time Code and MIDI clock.**
//!
//! AGPL-3.0-only and standalone — no dependencies beyond `std`. Timecode is how
//! lighting, sound and video agree on time, and the two classic failures are
//! both arithmetic: drop-frame conversions that are off at minute ten, and LTC
//! decoders that lose lock at anything but exactly nominal speed. This crate
//! aims to get both right, once, for anyone.
//!
//! * [`Timecode`] — frame-exact, never a float; ten rates from 23.976 to 60,
//!   including drop-frame at 29.97 and 59.94.
//! * [`ltc`] — linear timecode: biphase-mark encode to samples, decode from
//!   samples with direction and speed, and polarity checking.
//! * [`mtc`] — MIDI Time Code quarter-frame and full-frame messages.
//! * [`clock`] — MIDI beat clock: tempo, start/stop/continue, song position.
//! * [`mmc`] — MIDI Machine Control: a recorder's or a DAW's transport.
//!
//! What a show *does* with timecode — firing events, reconciling on a seek,
//! free-wheeling through a dropout — is not here. This crate is types and
//! wire formats.

pub mod clock;
pub mod ltc;
pub mod mmc;
pub mod mtc;
mod timecode;

pub use timecode::{FrameRate, Timecode, TimecodeError};
