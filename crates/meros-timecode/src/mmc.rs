// SPDX-License-Identifier: MIT
//! MIDI Machine Control (MIDI 1.0, RP-013): a recorder's or a DAW's
//! transport, as universal real-time `SysEx`, `F0 7F <device> 06 <command>
//! F7`. Locate carries a timecode in the MTC full-frame layout, its rate in
//! the hour byte.

use crate::Timecode;
use crate::mtc::{rate_code, time_of};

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
            MmcCommand::Locate(time_of(*hr, *mn, *sc, *fr)?)
        }
        _ => return None,
    };
    Some((device, command))
}

/// Every command in a complete message, which may carry several, in order:
/// the device they are for, and those this module knows. `None` if it is not
/// MIDI Machine Control.
///
/// A command up to `3F`, or from `78`, stands alone; one from `40` to `77` is
/// followed by a count and that many bytes. An extension, or a count past the
/// end, ends the list.
#[must_use]
pub fn decode_all(bytes: &[u8]) -> Option<(u8, Vec<MmcCommand>)> {
    let (&[0xf0, 0x7f, device, 0x06], rest) = bytes.split_first_chunk::<4>()? else {
        return None;
    };
    let mut rest = rest.strip_suffix(&[0xf7])?;
    let mut out = Vec::new();
    // Bounded: each turn takes at least one byte.
    while let Some((&code, after)) = rest.split_first() {
        let len = match code {
            0x01..=0x3f | 0x78..=0x7f => 0,
            0x40..=0x77 => match after.first() {
                Some(count) => 1 + usize::from(*count),
                None => break,
            },
            _ => break,
        };
        let (Some(item), Some(next)) = (rest.get(..=len), after.get(len..)) else {
            break;
        };
        let mut one = vec![0xf0, 0x7f, device, 0x06];
        one.extend_from_slice(item);
        one.push(0xf7);
        out.extend(decode(&one).map(|(_, command)| command));
        rest = next;
    }
    Some((device, out))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::FrameRate;

    /// Every command goes out as MMC and comes back; Locate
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

    /// The flags above a locate's minutes and frames are not part of its time.
    #[test]
    fn a_locate_with_flags_is_still_a_locate() {
        let at = Timecode::new(1, 2, 3, 4, FrameRate::F25).unwrap();
        let mut b = encode(ALL_DEVICES, MmcCommand::Locate(at));
        b[8] |= 0x40; // color frame
        b[10] |= 0x20; // the last byte is a status, not subframes
        assert_eq!(decode(&b), Some((ALL_DEVICES, MmcCommand::Locate(at))));
    }

    /// A deck may be told several things in one message; what is not known is
    /// passed over.
    #[test]
    fn a_message_may_carry_several_commands() {
        let at = Timecode::new(1, 2, 3, 4, FrameRate::F25).unwrap();
        let mut b = vec![0xf0, 0x7f, 0x10, 0x06, 0x01, 0x0a];
        let locate = encode(0x10, MmcCommand::Locate(at));
        b.extend_from_slice(&locate[4..locate.len() - 1]);
        b.extend_from_slice(&[0x47, 0x03, 0x01, 0x00, 0x00, 0x02, 0xf7]);
        assert_eq!(
            decode_all(&b),
            Some((
                0x10,
                vec![MmcCommand::Stop, MmcCommand::Locate(at), MmcCommand::Play]
            ))
        );
        // A count that runs past the end takes nothing with it.
        let short = [0xf0, 0x7f, 0x7f, 0x06, 0x02, 0x44, 0x06, 0x01, 0xf7];
        assert_eq!(decode_all(&short), Some((0x7f, vec![MmcCommand::Play])));
        assert_eq!(decode_all(&b[..b.len() - 1]), None, "unterminated");
        assert_eq!(decode_all(&[0xf0, 0x7e, 0x7f, 0x06, 0xf7]), None);
        // One command reads the same either way.
        let one = encode(1, MmcCommand::Pause);
        assert_eq!(decode_all(&one), Some((1, vec![MmcCommand::Pause])));
    }
}
