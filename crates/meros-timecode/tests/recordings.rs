// SPDX-License-Identifier: MIT
//! LTC as programs meet it: recordings the library did not make
//! (`tools/ltc_fixtures.py`, an encoder written apart from it), and audio as
//! a capture callback delivers it — in blocks of any size, inverted, noisy,
//! with a dropout, at either common sample rate.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use meros_timecode::ltc::{Decoded, Direction, LtcDecoder, LtcEncoder, LtcFrame, LtcSender};
use meros_timecode::{FrameRate, Timecode};

/// What a reader has after a recording: every frame, and the decoder.
fn read(wav: &[u8]) -> (Vec<Decoded>, LtcDecoder) {
    // 16-bit mono PCM at 48 kHz after a 44-byte header.
    let samples: Vec<f32> = wav[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0)
        .collect();
    let mut dec = LtcDecoder::new(48_000.0);
    let got = samples.chunks(480).flat_map(|b| dec.feed(b)).collect();
    (got, dec)
}

/// Every frame, in order, none rejected; the rate; and the time now.
#[test]
fn independent_recordings_are_read() {
    for (wav, frames, rate, now, user) in [
        (
            &include_bytes!("ltc/ltc_25_userbits.wav")[..],
            75,
            FrameRate::F25,
            "01:02:06:03",
            0x8765_4321,
        ),
        (
            include_bytes!("ltc/ltc_2997_drop.wav"),
            90,
            FrameRate::F2997Df,
            "00:01:02;27",
            0,
        ),
        // 3% fast, inverted, at -30 dBFS, across midnight.
        (
            include_bytes!("ltc/ltc_24_fast_inverted.wav"),
            72,
            FrameRate::F24,
            "00:00:00:23",
            0,
        ),
    ] {
        let (got, dec) = read(wav);
        // The first is locked on in, the last has no edge to end it.
        assert!(got.len() >= frames - 2, "{rate:?}: {}", got.len());
        assert_eq!(dec.health.rejected, 0, "{rate:?}");
        assert_eq!(dec.rate(), Some(rate));
        assert!(got.iter().all(|d| d.direction == Direction::Forward));
        assert!(got.iter().all(|d| d.frame.user == user), "{rate:?}");
        assert_eq!(got.last().unwrap().now(rate).unwrap().to_string(), now);
        let labels: Vec<_> = got
            .iter()
            .map(|d| d.frame.timecode(rate).unwrap())
            .collect();
        assert!(labels.windows(2).all(|w| w[0].add_frames(1) == w[1]));
    }
}

fn encode(start: Timecode, frames: i64, sample_rate: f64, level: f32) -> Vec<f32> {
    let mut enc = LtcEncoder::new(sample_rate, level);
    let mut out = Vec::new();
    for i in 0..frames {
        enc.frame(LtcFrame::of(start.add_frames(i)), start.rate, &mut out);
    }
    out
}

/// The rate is measured, not given: each of the seven LTC tells apart, from
/// the frames alone, running either way.
#[test]
fn the_rate_is_measured() {
    for rate in [
        FrameRate::F23976,
        FrameRate::F24,
        FrameRate::F25,
        FrameRate::F2997Df,
        FrameRate::F2997Nd,
        FrameRate::F30,
        FrameRate::F30Df,
    ] {
        let start = Timecode::new(10, 0, 0, 0, rate).unwrap();
        let mut audio = encode(start, 60, 48_000.0, 0.5);
        for _ in 0..2 {
            let mut dec = LtcDecoder::new(48_000.0);
            assert_eq!(dec.rate(), None, "nothing heard");
            dec.feed(&audio);
            assert_eq!(dec.rate(), Some(rate));
            audio.reverse();
        }
        // Off speed by 4%, the count where the frame number wraps still says
        // which it is.
        let mut dec = LtcDecoder::new(48_000.0);
        dec.feed(&encode(start, 60, 48_000.0 * 1.04, 0.5));
        let got = dec.rate().unwrap();
        assert_eq!(
            (got.nominal(), got.is_drop()),
            (rate.nominal(), rate.is_drop())
        );
    }
}

/// A recorder jams its clock to where each frame began, so that has to be
/// right to the sample, in blocks that end anywhere.
#[test]
fn each_frame_says_where_it_began() {
    for (rate, sample_rate) in [
        (FrameRate::F25, 48_000.0),
        (FrameRate::F30, 44_100.0),
        (FrameRate::F24, 48_000.0),
        (FrameRate::F2997Nd, 48_000.0),
    ] {
        let start = Timecode::new(10, 59, 58, 0, rate).unwrap();
        let audio = encode(start, 71, sample_rate, 0.5);
        let mut dec = LtcDecoder::new(sample_rate);
        let got: Vec<_> = audio.chunks(997).flat_map(|b| dec.feed(b)).collect();
        assert!(got.len() >= 68, "{rate:?}: {}", got.len());
        for d in &got {
            let tc = d.frame.timecode(rate).unwrap();
            let n = f64::from(tc.frames() - start.frames());
            let per_frame = sample_rate / rate.fps();
            assert!(
                (d.start as f64 - n * per_frame).abs() <= 2.0,
                "{tc}: {}",
                d.start
            );
            assert!(
                (d.at as f64 - (n + 1.0) * per_frame).abs() <= 2.0,
                "{tc}: {}",
                d.at
            );
        }
        assert!(got.windows(2).all(|w| w[0].at == w[1].start), "end to end");
    }
}

/// Inverted, with noise and two frames gone: everything else is read, and
/// the rate is not mistaken for another.
#[test]
fn inversion_noise_and_a_dropout() {
    let start = Timecode::new(10, 59, 58, 0, FrameRate::F25).unwrap();
    let mut audio = encode(start, 51, 48_000.0, 0.4);
    let mut seed = 1_u32;
    for s in &mut audio {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *s = -*s + ((seed >> 8) as f32 / (1 << 24) as f32 - 0.5) * 0.02;
    }
    audio[20 * 1920..22 * 1920].fill(0.0);
    let mut dec = LtcDecoder::new(48_000.0);
    let got = dec.feed(&audio);
    assert!(got.len() >= 46, "{}", got.len());
    let last = got.last().unwrap().frame.timecode(FrameRate::F25).unwrap();
    assert_eq!(last, start.add_frames(49));
    assert_eq!(dec.rate(), Some(FrameRate::F25));
}

/// A decoder never gives a time that was not sent, least of all first: from
/// audio that begins on a frame, and from the first frame after a locate. A
/// clock jammed to it would be wrong.
#[test]
fn locking_on_never_gives_a_wrong_time() {
    for rate in [
        FrameRate::F24,
        FrameRate::F25,
        FrameRate::F2997Df,
        FrameRate::F30,
    ] {
        for k in 0..60 {
            let start = Timecode::from_frames(k * 7919 + 3, rate);
            let there = start.add_frames(90_001);
            let mut sender = LtcSender::new(48_000.0, 0.4);
            let mut audio = Vec::new();
            for (from, at) in [(start, 0.0), (there, 1.5)] {
                for i in 0..6 {
                    let time = at + i as f64 / rate.fps();
                    sender.frame(from.add_frames(i), time, &mut audio);
                }
            }
            for sign in [1.0, -1.0] {
                let heard: Vec<f32> = audio.iter().map(|s| s * sign).collect();
                let got = LtcDecoder::new(48_000.0).feed(&heard);
                let sent = |d: &Decoded| {
                    let tc = d.frame.timecode(rate).unwrap();
                    (0..6).any(|i| start.add_frames(i) == tc || there.add_frames(i) == tc)
                };
                assert!(got.iter().all(sent), "{start}: {got:?}");
                // Of each six: the one it locks on in, and the last, whose
                // final edge never comes.
                assert!(got.len() >= 8, "{start}: {}", got.len());
            }
        }
    }
}
