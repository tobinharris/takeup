#!/usr/bin/env python3
"""Emit an anonymized, device-shaped TASCAM Model-12 track WAV for fixtures.

The real Model-12 lays each track as RIFF/WAVE with this chunk order:

    bext(1116) -> cue(2380) -> LIST(1984) -> fmt(16) -> data   (data LAST)

An *empty* placeholder is exactly that header with an empty `data` chunk, which
comes to exactly 5548 bytes (tascam_core::model::EMPTY_TRACK_BYTES) -- so slots
<= 5548 bytes read as TrackKind::Empty. A *recorded* track is the same header
with real 24-bit/44.1k mono PCM in `data`, so it is > 5548 bytes and decodable.

None of these bytes come from a real card: the bext/cue/LIST bodies are synthetic
placeholders of the right sizes (no personal data, no real markers), carrying a
plausible "TASCAM Model12" originator so the header reads like the real thing and
parses the same way (fmt is 24-bit mono 44100, data is last). That is all the
import template-splice and the engine's decoder need.

Usage:
    make_wav.py EMPTY  OUT                 # 5548-byte empty template
    make_wav.py REC    OUT [SECS] [FREQ]   # header + SECS of a quiet FREQ sine
"""

import math
import struct
import sys

RATE = 44100
BITS = 24
CHANNELS = 1
BLOCK_ALIGN = CHANNELS * (BITS // 8)  # 3
BYTE_RATE = RATE * BLOCK_ALIGN        # 132300

# Real device payload sizes. Their sum + chunk/RIFF headers + empty data == 5548.
BEXT_LEN = 1116
CUE_LEN = 2380
LIST_LEN = 1984
FMT_LEN = 16


def chunk(fourcc: bytes, body: bytes) -> bytes:
    out = fourcc + struct.pack("<I", len(body)) + body
    if len(body) % 2 == 1:
        out += b"\x00"  # word-align pad
    return out


def bext_body() -> bytes:
    # Synthetic stand-in for the device header we must preserve verbatim on a
    # splice. First bytes name the "originator"; the rest is zero padding.
    body = bytearray(BEXT_LEN)
    tag = b"TASCAM Model12 (fixture, synthetic)"
    body[: len(tag)] = tag
    return bytes(body)


def fmt_body() -> bytes:
    return struct.pack(
        "<HHIIHH", 1, CHANNELS, RATE, BYTE_RATE, BLOCK_ALIGN, BITS
    )  # PCM(1), mono, 44100, 132300, blockAlign 3, 24-bit


def header(data_body: bytes) -> bytes:
    body = b"WAVE"
    body += chunk(b"bext", bext_body())
    body += chunk(b"cue ", bytes(CUE_LEN))
    body += chunk(b"LIST", bytes(LIST_LEN))
    body += chunk(b"fmt ", fmt_body())
    body += chunk(b"data", data_body)  # LAST
    return b"RIFF" + struct.pack("<I", len(body)) + body


def sine_pcm24(secs: float, freq: float) -> bytes:
    n = int(RATE * secs)
    amp = 0.18 * (2 ** 23 - 1)  # quiet, leaves headroom
    out = bytearray()
    for i in range(n):
        v = int(amp * math.sin(2 * math.pi * freq * i / RATE))
        out += struct.pack("<i", v)[:3]  # little-endian 24-bit
    return bytes(out)


def main() -> int:
    if len(sys.argv) < 3:
        sys.stderr.write(__doc__)
        return 2
    kind, out = sys.argv[1].upper(), sys.argv[2]
    if kind == "EMPTY":
        data = b""
    elif kind == "REC":
        secs = float(sys.argv[3]) if len(sys.argv) > 3 else 1.0
        freq = float(sys.argv[4]) if len(sys.argv) > 4 else 220.0
        data = sine_pcm24(secs, freq)
    else:
        sys.stderr.write(f"unknown kind {kind!r}\n")
        return 2

    blob = header(data)
    if kind == "EMPTY" and len(blob) != 5548:
        sys.stderr.write(f"BUG: empty template is {len(blob)} bytes, want 5548\n")
        return 1
    with open(out, "wb") as f:
        f.write(blob)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
