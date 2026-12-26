#!/usr/bin/env python3
"""Deterministic NQ81: symmetric group-32 W8 weights, f32 norm/scales.
Not ternary training or an implementation of FluxBin/T-MAC.
"""
import hashlib
import math
from pathlib import Path
import struct

SOURCE_SHA256 = 'b0a507e7ad0f626624f17112325e66691f9076d622e1d3274d103d00299f2696'
GROUP = 32

def pack(source: bytes) -> bytes:
    if hashlib.sha256(source).hexdigest() != SOURCE_SHA256:
        raise ValueError('only the pinned, verified TinyStories checkpoint is supported by this converter')
    d, h, layers, heads, kv_heads, vocab, seq = struct.unpack_from('<7i', source)
    kv = d * kv_heads // heads
    out = bytearray(b'NQ81' + source[:28])
    at = 28
    def floats(n):
        nonlocal at
        data = source[at:at + n * 4]
        at += n * 4
        return data
    def norm(n):
        out.extend(floats(n))
    def matrix(rows, cols):
        values = struct.unpack('<' + 'f' * (rows * cols), floats(rows * cols))
        for r in range(rows):
            for c in range(0, cols, GROUP):
                v = values[r * cols + c:r * cols + min(c + GROUP, cols)]
                scale = max(map(abs, v)) / 127
                scale = struct.unpack('<f', struct.pack('<f', scale))[0]
                out.extend(struct.pack('<f', scale))
                for x in v:
                    q = 0 if scale == 0 else min(127, int(math.floor(abs(x / scale) + .5)))
                    out.extend(struct.pack('b', -q if x < 0 else q))
    matrix(vocab, d)
    norm(layers * d)
    matrix(layers * d, d)
    matrix(layers * kv, d)
    matrix(layers * kv, d)
    matrix(layers * d, d)
    norm(layers * d)
    matrix(layers * h, d)
    matrix(layers * d, h)
    matrix(layers * h, d)
    norm(d)
    at += seq * (d // heads) * 4  # obsolete RoPE tables, regenerated per position
    assert at == len(source)
    return bytes(out)

def main():
    root = Path(__file__).resolve().parents[2] / 'build' / 'models'
    data = pack((root / 'stories260K.bin').read_bytes())
    dest = root / 'stories260K.nq8'
    dest.write_bytes(data)
    print(f'NQ81 bytes={len(data)} sha256={hashlib.sha256(data).hexdigest()}')

if __name__ == '__main__':
    main()
