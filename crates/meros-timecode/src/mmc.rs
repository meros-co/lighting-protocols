// SPDX-License-Identifier: AGPL-3.0-only
//! MIDI Machine Control (MIDI 1.0, RP-013): a recorder's or a DAW's
//! transport, as universal real-time `SysEx`, `F0 7F <device> 06 <command>
//! F7`. Locate carries a timecode in the MTC full-frame layout, its rate in
//! the hour byte.

use crate::mtc::{rate_code, rate_of};
use crate::{FrameRate, Timecode};

/// The device id every device answers to.
pub const ALL_DEVICES: u8 = 0x7f;

/// A transport command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MmcCommand {
    /// `01`.
    Stop,
    /// `02`.
    Play,
    /// `03`: play once a locate has finished.
    DeferredPlay,
    /// `04`.
    FastForward,
    /// `05`.
    Rewind,
    /// `06`: punch in.
    RecordStrobe,
    /// `07`: punch out.
    RecordExit,
    /// `08`.
    RecordPause,
    /// `09`.
    Pause,
    /// `44 06 01`: go to a time.
    Locate(Timecode),
}

impl MmcCommand {
    const fn code(self) -> u8 {
        match self {
            Self::Stop => 0x01,
            Self::Play => 0x02,
            Self::DeferredPlay => 0x03,
            Self::FastForward => 0x04,
            Self::Rewind => 0x05,
            Self::RecordStrobe => 0x06,
            Self::RecordExit => 0x07,
            Self::RecordPause => 0x08,
            Self::Pause => 0x09,
            Self::Locate(_) => 0x44,
        }
    }
}

/// The message for `device`; above 30 fps a locate names the carried pair.
#[must_use]
pub fn encode(device: u8, command: MmcCommand) -> Vec<u8> {
    let mut out = vec![0xf0, 0x7f, device & 0x7f, 0x06, command.code()];
    if let MmcCommand::Locate(tc) = command {
        let tc = tc.carried();
        out.extend([
            0x06,
            0x01,
            tc.h | rate_code(tc.rate) << 5,
            tc.m,
            tc.s,
            tc.f,
            0,
        ]);
    }
    out.push(0xf7);
    out
}

/// A complete message: the device it is for and the command; `None` if it
/// is not MIDI Machine Control this module knows.
#[must_use]
pub fn decode(bytes: &[u8]) -> Option<(u8, MmcCommand)> {
    let (&[0xf0, 0x7f, device, 0x06, code], rest) = bytes.split_first_chunk::<5>()? else {
        return None;
    };
    let command = match (code, rest) {
        (0x01, [0xf7]) => MmcCommand::Stop,
        (0x02, [0xf7]) => MmcCommand::Play,
        (0x03, [0xf7]) => MmcCommand::DeferredPlay,
        (0x04, [0xf7]) => MmcCommand::FastForward,
        (0x05, [0xf7]) => MmcCommand::Rewind,
        (0x06, [0xf7]) => MmcCommand::RecordStrobe,
        (0x07, [0xf7]) => MmcCommand::RecordExit,
        (0x08, [0xf7]) => MmcCommand::RecordPause,
        (0x09, [0xf7]) => MmcCommand::Pause,
        (0x44, [0x06, 0x01, hr, mn, sc, fr, _, 0xf7]) => {
            let rate: FrameRate = rate_of(hr >> 5);
            MmcCommand::Locate(Timecode::new(hr & 0x1f, *mn, *sc, *fr, rate).ok()?)
        }
        _ => return None,
    };
    Some((device, command))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    /// `PH-TC-009`: every command goes out as MMC and comes back; Locate
    /// carries its time and rate.
    #[test]
    fn mmc_round_trips() {
        let at = Timecode::new(1, 2, 3, 4, FrameRate::F2997Df).unwrap();
        for c in [
            MmcCommand::Stop,
            MmcCommand::Play,
            MmcCommand::DeferredPlay,
            MmcCommand::FastForward,
            MmcCommand::Rewind,
            MmcCommand::RecordStrobe,
            MmcCommand::RecordExit,
            MmcCommand::RecordPause,
            MmcCommand::Pause,
            MmcCommand::Locate(at),
        ] {
            assert_eq!(
                decode(&encode(ALL_DEVICES, c)),
                Some((ALL_DEVICES, c)),
                "{c:?}"
            );
        }
        assert_eq!(
            encode(0x10, MmcCommand::Play),
            vec![0xf0, 0x7f, 0x10, 0x06, 0x02, 0xf7]
        );
        assert_eq!(
            encode(ALL_DEVICES, MmcCommand::Locate(at)),
            vec![
                0xf0, 0x7f, 0x7f, 0x06, 0x44, 0x06, 0x01, 0x41, 2, 3, 4, 0, 0xf7
            ]
        );
        let fifty = Timecode::new(0, 0, 1, 11, FrameRate::F50).unwrap();
        let Some((_, MmcCommand::Locate(back))) = decode(&encode(1, MmcCommand::Locate(fifty)))
        else {
            panic!("a locate");
        };
        assert_eq!((back.rate, back.f), (FrameRate::F25, 5), "the carried pair");
        assert_eq!(
            decode(&[0xf0, 0x7f, 0x7f, 0x06, 0x02]),
            None,
            "unterminated"
        );
        assert_eq!(
            decode(&[0xf0, 0x7e, 0x7f, 0x06, 0x02, 0xf7]),
            None,
            "not real-time"
        );
        assert_eq!(
            decode(&[0xf0, 0x7f, 0x7f, 0x06, 0x4f, 0xf7]),
            None,
            "unknown"
        );
    }
}
