# SPDX-License-Identifier: MIT
"""Writes the LTC recordings the timecode tests read.

An encoder written from SMPTE ST 12-1 (the 80-bit LTC frame, biphase-mark
coding, the sync word and the polarity bit), separately from the library's
encoder, so the decoder is checked against something it did not make. The
recordings carry what a real feed does: a band-limited edge, noise, a low
level, inverted polarity and an off-speed clock.

    python tools/ltc_fixtures.py crates/meros-timecode/tests/ltc

Each file's expected last frame is printed; tests/recordings.rs asserts them.
Standard library only.
"""

from __future__ import annotations

import math
import random
import struct
import sys
import wave
from pathlib import Path

RATE = 48_000
SYNC = [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1]


def bits_of(value: int, n: int) -> list[int]:
    return [(value >> i) & 1 for i in range(n)]


def frame_bits(h: int, m: int, s: int, f: int, fps: int, drop: bool, user: list[int]) -> list[int]:
    """The 80 bits of one frame, bit 0 first (ST 12-1 table)."""
    b = [0] * 80
    b[0:4] = bits_of(f % 10, 4)
    b[4:8] = bits_of(user[0], 4)
    b[8:10] = bits_of(f // 10, 2)
    b[10] = 1 if drop else 0
    b[12:16] = bits_of(user[1], 4)
    b[16:20] = bits_of(s % 10, 4)
    b[20:24] = bits_of(user[2], 4)
    b[24:27] = bits_of(s // 10, 3)
    b[28:32] = bits_of(user[3], 4)
    b[32:36] = bits_of(m % 10, 4)
    b[36:40] = bits_of(user[4], 4)
    b[40:43] = bits_of(m // 10, 3)
    b[44:48] = bits_of(user[5], 4)
    b[48:52] = bits_of(h % 10, 4)
    b[52:56] = bits_of(user[6], 4)
    b[56:58] = bits_of(h // 10, 2)
    b[60:64] = bits_of(user[7], 4)
    b[64:80] = SYNC
    # The polarity bit (27 at 30-type rates, 59 at 25) makes the number of
    # zeros in the frame even, so every frame starts on the same edge.
    polarity = 59 if fps == 25 else 27
    b[polarity] = 0
    if (80 - sum(b)) % 2:
        b[polarity] = 1
    return b


def advance(t: tuple[int, int, int, int], fps: int, drop: bool) -> tuple[int, int, int, int]:
    h, m, s, f = t
    f += 1
    if f == fps:
        f, s = 0, s + 1
        if s == 60:
            s, m = 0, m + 1
            if m == 60:
                m, h = 0, (h + 1) % 24
            # Drop frame: frames 0 and 1 are skipped at the start of each
            # minute except every tenth.
            if drop and m % 10 != 0:
                f = 2
    return h, m, s, f


def show(t, drop: bool) -> str:
    h, m, s, f = t
    return f"{h:02}:{m:02}:{s:02}{';' if drop else ':'}{f:02}"


def render(start, frames: int, fps: int, frame_rate: float, drop: bool, user: list[int],
           level_db: float, speed: float, invert: bool, noise_db: float, seed: int):
    rng = random.Random(seed)
    per_bit = RATE / (frame_rate * speed * 80)
    amp = 10 ** (level_db / 20) * (-1 if invert else 1)
    noise = 10 ** (noise_db / 20)
    # A one-pole low-pass at 6 kHz rounds the edges as a cable and input do.
    alpha = 1 - math.exp(-2 * math.pi * 6000 / RATE)
    out, level, filt, pos = [], 1.0, 0.0, 0.0
    t = start
    for _ in range(frames):
        for bit in frame_bits(*t, fps, drop, user):
            # Biphase mark: a transition at every cell start, and one more
            # in the middle of a 1.
            level = -level
            half = per_bit / 2
            for k in range(2):
                if k == 1 and bit:
                    level = -level
                pos += half
                while len(out) < int(pos):
                    filt += alpha * (level - filt)
                    out.append(amp * filt + noise * rng.uniform(-1, 1))
        last = t
        t = advance(t, fps, drop)
    return out, last


def write(path: Path, samples: list[float]) -> None:
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(
            struct.pack("<h", max(-32768, min(32767, round(x * 32767)))) for x in samples
        ))


CASES = [
    # name, start, frames, fps, rate, drop, user bits, level, speed, invert, noise
    ("ltc_25_userbits", (1, 2, 3, 4), 75, 25, 25.0, False, [1, 2, 3, 4, 5, 6, 7, 8],
     -20.0, 1.0, False, -60.0),
    ("ltc_2997_drop", (0, 0, 59, 26), 90, 30, 30000 / 1001, True, [0] * 8,
     -12.0, 1.0, False, -55.0),
    ("ltc_24_fast_inverted", (23, 59, 58, 0), 72, 24, 24.0, False, [0] * 8,
     -30.0, 1.03, True, -60.0),
]


def main() -> int:
    folder = Path(sys.argv[1] if len(sys.argv) > 1 else "crates/meros-timecode/tests/ltc")
    folder.mkdir(parents=True, exist_ok=True)
    for i, (name, start, frames, fps, rate, drop, user, level, speed, invert, noise) in enumerate(CASES):
        samples, last = render(start, frames, fps, rate, drop, user, level, speed, invert, noise, i)
        write(folder / f"{name}.wav", samples)
        print(f"{name}.wav: {len(samples) / RATE:.2f} s, last frame {show(last, drop)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
