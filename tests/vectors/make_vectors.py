"""Makes the small test files the decompressor unit tests check against.

Each file is squeezed by a DIFFERENT program than PSXP (Python's zlib and lzma, the
"zstandard" package, ffmpeg's FLAC encoder), so the tests show PSXP's own decoders
agree with real encoders.

Run it with a Python that has the "zstandard" package (Blender's bundled Python does):
    python -I tests/vectors/make_vectors.py
and with ffmpeg on the PATH for the FLAC files.
"""
import lzma
import os
import struct
import subprocess
import sys
import tempfile
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))


def out(name, data):
    with open(os.path.join(HERE, name), "wb") as f:
        f.write(data)


def out_hex(name, data):
    h = data.hex()
    out(name, ("\n".join(h[i:i + 64] for i in range(0, len(h), 64)) + "\n").encode())


def lcg_bytes(seed, n):
    x, r = seed, bytearray()
    for _ in range(n):
        x = (x * 1103515245 + 12345) & 0xFFFFFFFF
        r.append((x >> 16) & 255)
    return bytes(r)


# ----- deflate (inflate.rs) -----
def raw_deflate(d, level=9):
    c = zlib.compressobj(level, zlib.DEFLATED, -15)
    return c.compress(d) + c.flush()


out_hex("deflate_dynamic.hex", raw_deflate(b"The quick brown fox jumps over the lazy dog. " * 20 + bytes(range(256))
                                           + bytes(97 + (b & 7) for b in lcg_bytes(99, 3000))))

# ----- lzma (lzma.rs) -----
text = b"".join(("line %d: the quick brown fox %d\n" % (i, i * i % 97)).encode() for i in range(200))
out_hex("lzma_text.hex", lzma.compress(text, format=lzma.FORMAT_ALONE))
c = lzma.LZMACompressor(format=lzma.FORMAT_RAW, filters=[{"id": lzma.FILTER_LZMA1, "lc": 3, "lp": 0, "pb": 2, "dict_size": 1 << 16}])
out_hex("lzma_binary.hex", c.compress(lcg_bytes(12345, 3000) * 2) + c.flush())

# ----- zstd (zstd.rs) -----
try:
    import zstandard
except ImportError:
    zstandard = None
    print("no zstandard package: skipping the zstd files", file=sys.stderr)
if zstandard:
    ztext = b"".join(("%d: PSXP reads discs. The quick brown fox %d jumps.\n" % (i, i * 7 % 13)).encode() for i in range(400))
    noise = lcg_bytes(7, 5000)
    noise += noise[1000:3000]
    mixed = bytes((i // 1000) & 255 if i % 1000 < 980 else ((i * 2654435761) & 0xFFFFFFFF) >> 24 for i in range(300000))
    inputs = [b"", b"a", ztext, noise, b"\x55" * 200000, mixed]
    for which, level in [(0, 3), (1, 3), (2, 1), (2, 19), (3, 3), (3, 19), (4, 3), (5, 1), (5, 19)]:
        z = zstandard.ZstdCompressor(level=level, write_checksum=True, write_content_size=True)
        out("zstd_%d_l%d.zst" % (which, level), z.compress(inputs[which]))

# ----- flac (flac.rs) -----
pcm = bytearray()
x = 1
for i in range(5000):
    x = (x * 1103515245 + 12345) & 0xFFFFFFFF
    noise = ((x >> 16) & 0x3F) - 32
    pcm += struct.pack("<hh", ((i * 3) % 2000 - 1000) * 20 + noise, (i * 11) % 30000 - 15000)


def flac(name, raw, *opts, strip=True):
    with tempfile.TemporaryDirectory() as t:
        src, dst = os.path.join(t, "in.raw"), os.path.join(t, "out.flac")
        open(src, "wb").write(raw)
        subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "s16le", "-ar", "44100", "-ac", "2",
                        "-i", src, *opts, "-bitexact", dst], check=True)
        d = open(dst, "rb").read()
    if strip:
        # keep only the frames, like a CHD does
        p = 4
        while True:
            last, n = d[p] & 0x80, int.from_bytes(d[p + 1:p + 4], "big")
            p += 4 + n
            if last:
                break
        d = d[p:]
    out(name, d)


flac("flac_level0.flac", pcm, "-compression_level", "0", strip=False)
flac("flac_level8.flac", pcm, "-compression_level", "8")
for mode, n in [("indep", 0), ("left_side", 1), ("right_side", 2), ("mid_side", 3)]:
    flac("flac_%s.flac" % mode, pcm, "-ch_mode", str(n))
flac("flac_silence.flac", bytes(4096 * 4))
print("done")
