"""Builds test disc images in every format PSXP reads, so the readers can be checked.

    python -I tests/mkdiscs.py make OUTDIR [BOOT.EXE]
        Makes a tiny PlayStation test disc from scratch (an ISO 9660 file system with
        SYSTEM.CNF, a PS-EXE to boot, a data file, a few XA (Form 2) sectors, and two CD
        audio tracks with pregaps), then writes it as .cue/.bin, .iso, .chd (every codec,
        v3/v4/v5, parent/child), .pbp (one and two discs), and .m3u.

    python -I tests/mkdiscs.py convert GAME.cue OUTDIR [pbp | iso | CODECS]
        Converts a .cue/.bin you made yourself into .pbp, .iso, or a .chd squeezed with
        CODECS (comma-separated, default cdlz,cdzl,cdfl), for checking PSXP against a
        real game.

The compressors are Python's zlib and lzma, the "zstandard" package, and ffmpeg's FLAC
encoder: none of them is PSXP's code, so these files check PSXP's decoders against other
people's encoders. The container layouts (CHD map, PBP index) follow the published
format descriptions. Needs a Python with "zstandard" (Blender's bundled Python has it)
and ffmpeg on the PATH.
"""
import binascii
import hashlib
import heapq
import lzma
import mmap
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib

try:
    import zstandard
except ImportError:
    zstandard = None

RAW = 2352
SUB = 96
FRAME = RAW + SUB
SYNC = b"\x00" + b"\xff" * 10 + b"\x00"

# =========================================================================================
# Sectors (ECMA-130): EDC and ECC
# =========================================================================================
EDC_T = []
for i in range(256):
    e = i
    for _ in range(8):
        e = (e >> 1) ^ (0xD8018001 if e & 1 else 0)
    EDC_T.append(e)


def edc(d):
    e = 0
    for b in d:
        e = (e >> 8) ^ EDC_T[(e ^ b) & 255]
    return e


ECC_F = [((i << 1) ^ (0x11D if i & 0x80 else 0)) & 255 for i in range(256)]
ECC_B = [0] * 256
for i in range(256):
    ECC_B[i ^ ECC_F[i]] = i


def _ecc_block(s, majors, minors, mult, inc, dest):
    size = majors * minors
    for major in range(majors):
        idx = (major >> 1) * mult + (major & 1)
        a = b = 0
        for _ in range(minors):
            v = s[12 + idx]
            idx += inc
            if idx >= size:
                idx -= size
            a ^= v
            b ^= v
            a = ECC_F[a]
        a = ECC_B[ECC_F[a] ^ b]
        s[dest + major] = a
        s[dest + major + majors] = a ^ b


def ecc(s, zero_address):
    """fill in P and Q parity (s is a bytearray of 2352)"""
    saved = bytes(s[12:16])
    if zero_address:
        s[12:16] = b"\0\0\0\0"
    _ecc_block(s, 86, 24, 2, 86, 0x81C)
    _ecc_block(s, 52, 43, 86, 88, 0x8C8)
    s[12:16] = saved


def bcd(v):
    return ((v // 10) << 4) | (v % 10)


def header(lba, mode):
    t = lba + 150
    return SYNC + bytes([bcd(t // 4500), bcd(t // 75 % 60), bcd(t % 75), mode])


def form1(lba, data, submode=0x08):
    s = bytearray(header(lba, 2) + bytes([0, 0, submode, 0]) * 2 + data.ljust(2048, b"\0") + bytes(280))
    s[2072:2076] = struct.pack("<I", edc(s[16:2072]))
    ecc(s, True)
    return bytes(s)


def form2(lba, data, submode=0x20):
    s = bytearray(header(lba, 2) + bytes([1, 1, submode, 0]) * 2 + data.ljust(2324, b"\0") + bytes(4))
    s[2348:2352] = struct.pack("<I", edc(s[16:2348]))
    return bytes(s)


def mode1(lba, data):
    s = bytearray(header(lba, 1) + data.ljust(2048, b"\0") + bytes(288))
    s[2064:2068] = struct.pack("<I", edc(s[0:2064]))
    ecc(s, False)
    return bytes(s)


def ecc_ok_as_is(s):
    """MAME's test before it strips a sector's ECC: sync right, and the parity computed
    over the sector exactly as it is (header included) matches"""
    if s[:12] != SYNC or s[15] != 1:  # (Mode 2 sectors never pass: their ECC skips the header)
        return False
    t = bytearray(s)
    ecc(t, False)
    return t[0x81C:RAW] == s[0x81C:RAW]


def lcg(seed, n):
    x, out = seed, bytearray(n)
    for i in range(n):
        x = (x * 1103515245 + 12345) & 0xFFFFFFFF
        out[i] = (x >> 16) & 255
    return bytes(out)


# =========================================================================================
# A tiny ISO 9660 file system
# =========================================================================================
def both16(v):
    return struct.pack("<H", v) + struct.pack(">H", v)


def both32(v):
    return struct.pack("<I", v) + struct.pack(">I", v)


DATE = bytes([126, 12, 8, 12, 0, 0, 0])


def dirrec(name, lba, size, is_dir):
    n = len(name)
    r = bytes([0, 0]) + both32(lba) + both32(size) + DATE + bytes([2 if is_dir else 0, 0, 0]) + both16(1) + bytes([n]) + name
    if len(r) % 2:
        r += b"\0"
    return bytes([len(r)]) + r[1:]


def build_ps1_disc(volume, exe, seed, audio=True, mode1_disc=False):
    """Returns (sectors: list of 2352-byte bytes, tracks: list of dicts)."""
    files = []  # (name, data, form2?)
    if not mode1_disc:
        files.append((b"SYSTEM.CNF;1", b"BOOT = cdrom:\\PSX.EXE;1\r\nTCB = 4\r\nEVENT = 10\r\nSTACK = 801FFFF0\r\n", False))
        files.append((b"PSX.EXE;1", exe, False))
    # some random data (doesn't squeeze: stored as-is), some zeros and some repeats
    rnd = lcg(seed, 2048 * 40)
    big = rnd + bytes(2048 * 24) + rnd[: 2048 * 16] * 2 + (volume * 300)[: 2048 * 8]
    files.append((b"DATA.BIN;1", big, False))
    if not mode1_disc:
        files.append((b"MOVIE.STR;1", lcg(seed + 1, 2324 * 8), True))
    lba = 23
    placed = []
    for name, data, f2 in files:
        n = max(1, -(-len(data) // (2324 if f2 else 2048)))
        placed.append((name, data, f2, lba, n))
        lba += n
    data_end = lba + 2  # a couple of empty sectors at the end of the track
    root = dirrec(b"\0", 22, 2048, True) + dirrec(b"\1", 22, 2048, True)
    for name, data, f2, at, n in placed:
        root += dirrec(name, at, len(data) if not f2 else n * 2048, False)
    root = root.ljust(2048, b"\0")
    ptl = bytes([1, 0]) + struct.pack("<I", 22) + struct.pack("<H", 1) + b"\0\0"
    ptm = bytes([1, 0]) + struct.pack(">I", 22) + struct.pack(">H", 1) + b"\0\0"
    pvd = bytearray(2048)
    pvd[0:6] = b"\x01CD001"
    pvd[6] = 1
    pvd[8:40] = b"PLAYSTATION".ljust(32)
    pvd[40:72] = volume.ljust(32)
    pvd[80:88] = both32(data_end)
    pvd[120:124] = both16(1)
    pvd[124:128] = both16(1)
    pvd[128:132] = both16(2048)
    pvd[132:140] = both32(len(ptl))
    pvd[140:144] = struct.pack("<I", 18)
    pvd[148:152] = struct.pack(">I", 19)
    pvd[156:190] = dirrec(b"\0", 22, 2048, True)
    pvd[190:813] = b" " * 623
    pvd[813:881] = b"0" * 16 + b"\0" + b"0" * 16 + b"\0" + b"0" * 16 + b"\0" + b"0" * 16 + b"\0"
    pvd[881] = 1
    term = b"\xffCD001\x01".ljust(2048, b"\0")
    cooked = {16: bytes(pvd), 17: term, 18: ptl, 19: ptm, 20: b"", 21: b"", 22: root}
    if not mode1_disc:
        cooked[4] = b"          Licensed  by          Sony Computer Entertainment Amer  ica "
    sectors = []
    mk = mode1 if mode1_disc else form1
    for i in range(23):
        if mode1_disc:
            sectors.append(mode1(i, cooked.get(i, b"")))
        else:
            sub = 0x89 if i in (16, 22) else (0x09 if i in (17,) else 0x08)
            sectors.append(form1(i, cooked.get(i, b""), sub))
    for name, data, f2, at, n in placed:
        for k in range(n):
            if f2:
                sectors.append(form2(at + k, data[k * 2324:(k + 1) * 2324], 0x64))
            elif mode1_disc:
                sectors.append(mode1(at + k, data[k * 2048:(k + 1) * 2048]))
            else:
                sectors.append(form1(at + k, data[k * 2048:(k + 1) * 2048], 0x89 if k == n - 1 else 0x08))
    while len(sectors) < data_end:
        sectors.append(mk(len(sectors), b""))
    tracks = [dict(num=1, kind="MODE1_RAW" if mode1_disc else "MODE2_RAW", index0=0, index1=0, end=len(sectors))]
    if audio:
        for num, frames, freq in [(2, 300, 31), (3, 200, 57)]:
            i0 = len(sectors)
            sectors += [bytes(RAW)] * 150  # 2-second pregap of silence
            i1 = len(sectors)
            for f in range(frames):
                s = bytearray()
                for k in range(588):
                    t = f * 588 + k
                    left = ((t * freq) % 4000 - 2000) * 8
                    right = -left // 2 + (t % 7) * 100
                    s += struct.pack("<hh", left, right)
                sectors.append(bytes(s))
            tracks.append(dict(num=num, kind="AUDIO", index0=i0, index1=i1, end=len(sectors)))
    return sectors, tracks


def msf(lba):
    return "%02d:%02d:%02d" % (lba // 4500, lba // 75 % 60, lba % 75)


def write_cue(out_dir, name, sectors, tracks):
    with open(os.path.join(out_dir, name + ".bin"), "wb") as f:
        for s in sectors:
            f.write(s)
    lines = ['FILE "%s.bin" BINARY' % name]
    for t in tracks:
        lines.append("  TRACK %02d %s" % (t["num"], "AUDIO" if t["kind"] == "AUDIO" else ("MODE1/2352" if t["kind"] == "MODE1_RAW" else "MODE2/2352")))
        if t["index0"] != t["index1"]:
            lines.append("    INDEX 00 " + msf(t["index0"]))
        lines.append("    INDEX 01 " + msf(t["index1"]))
    open(os.path.join(out_dir, name + ".cue"), "w").write("\n".join(lines) + "\n")


def read_cue(path):
    """A single-.bin cue sheet -> (sector reader, tracks)"""
    d = os.path.dirname(path)
    tracks, cur, binf = [], None, None
    for line in open(path):
        w = line.split()
        if not w:
            continue
        if w[0].upper() == "FILE":
            if binf:
                raise SystemExit("only single-.bin cue sheets are supported here")
            binf = os.path.join(d, line.split('"')[1])
        elif w[0].upper() == "TRACK":
            cur = dict(num=int(w[1]), kind="AUDIO" if w[2].upper() == "AUDIO" else ("MODE1_RAW" if w[2].upper().startswith("MODE1") else "MODE2_RAW"))
            tracks.append(cur)
        elif w[0].upper() == "INDEX":
            m, s, f = map(int, w[2].split(":"))
            v = (m * 60 + s) * 75 + f
            cur["index%d" % int(w[1])] = v
    f = open(binf, "rb")
    mm = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
    n = len(mm) // RAW
    for i, t in enumerate(tracks):
        t.setdefault("index0", t["index1"])
        t["end"] = tracks[i + 1].get("index0", tracks[i + 1]["index1"]) if i + 1 < len(tracks) else n
    return (lambda lba: mm[lba * RAW:(lba + 1) * RAW]), n, tracks


# =========================================================================================
# Compressors (none of them PSXP's)
# =========================================================================================
def deflate(d):
    c = zlib.compressobj(9, zlib.DEFLATED, -15)
    return c.compress(d) + c.flush()


def lzma_raw(d):
    c = lzma.LZMACompressor(format=lzma.FORMAT_RAW, filters=[{"id": lzma.FILTER_LZMA1, "preset": 6, "lc": 3, "lp": 0, "pb": 2}])
    return c.compress(d) + c.flush()


def zstd(d):
    return zstandard.ZstdCompressor(level=10).compress(d)


def flac_frames(pcm, big_endian, block_samples):
    """FLAC-encode 16-bit stereo PCM with ffmpeg, one frame per `block_samples`, and return
    the frames (each one decodes on its own)."""
    with tempfile.TemporaryDirectory() as t:
        src, dst = os.path.join(t, "in.raw"), os.path.join(t, "out.flac")
        open(src, "wb").write(pcm)
        subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "s16be" if big_endian else "s16le", "-ar", "44100",
                        "-ac", "2", "-i", src, "-frame_size", str(block_samples), "-compression_level", "5", "-bitexact", dst], check=True)
        d = open(dst, "rb").read()
    p = 4
    while True:  # skip the "fLaC" header and metadata
        last, n = d[p] & 0x80, int.from_bytes(d[p + 1:p + 4], "big")
        p += 4 + n
        if last:
            break
    # split at frame boundaries: a frame ends where the CRC-16 of everything so far is 0
    frames, start = [], p
    while start < len(d):
        q = start + 2
        while True:
            q = d.find(b"\xff\xf8", q + 1)
            if q < 0:
                q = len(d)
            if crc16_flac(d[start:q]) == 0:
                break
            if q == len(d):
                raise SystemExit("couldn't split the FLAC frames")
        frames.append(d[start:q])
        start = q
    return frames


CRC16_FLAC_T = []
for i in range(256):
    c = i << 8
    for _ in range(8):
        c = ((c << 1) ^ 0x8005) & 0xFFFF if c & 0x8000 else (c << 1) & 0xFFFF
    CRC16_FLAC_T.append(c)


def crc16_flac(d):
    c = 0
    for b in d:
        c = ((c << 8) & 0xFFFF) ^ CRC16_FLAC_T[(c >> 8) ^ b]
    return c


def crc16(d):  # CHD v5's CRC-16 (CCITT: polynomial 0x1021, start 0xFFFF)
    return binascii.crc_hqx(d, 0xFFFF)


# =========================================================================================
# CHD
# =========================================================================================
def tag(s):
    return struct.unpack(">I", s)[0]


def chd_frames(read, tracks, store_pregaps=True):
    """The disc as CHD frames (2352 + 96 zero subcode bytes; audio byte-swapped to
    big-endian; each track padded to a multiple of 4 frames) and the CHT2 metadata."""
    frames, meta = [], []
    for t in tracks:
        first = t["index0"] if store_pregaps else t["index1"]
        pregap = t["index1"] - t["index0"]
        n = t["end"] - first
        for lba in range(first, t["end"]):
            s = read(lba)
            if t["kind"] == "AUDIO":
                b = bytearray(s)
                b[0::2], b[1::2] = s[1::2], s[0::2]
                s = bytes(b)
            frames.append(s + bytes(SUB))
        frames += [bytes(FRAME)] * ((-n) % 4)
        pgtype = ("V" if store_pregaps else "") + t["kind"]
        meta.append("TRACK:%d TYPE:%s SUBTYPE:NONE FRAMES:%d PREGAP:%d PGTYPE:%s PGSUB:RW POSTGAP:0" % (t["num"], t["kind"], n, pregap, pgtype))
    return frames, meta


def cd_split(hunk, frames, base, sub):
    """cdzl/cdlz/cdzs: ECC bitmap + base length + squeezed sectors + squeezed subcode"""
    hb = len(hunk)
    ecc_bits = bytearray((frames + 7) // 8)
    main, subc = bytearray(), bytearray()
    for f in range(frames):
        s = bytearray(hunk[f * FRAME:f * FRAME + RAW])
        if ecc_ok_as_is(s):
            ecc_bits[f // 8] |= 1 << (f % 8)
            s[0:12] = bytes(12)
            s[0x81C:RAW] = bytes(RAW - 0x81C)
        main += s
        subc += hunk[f * FRAME + RAW:(f + 1) * FRAME]
    b = base(bytes(main))
    nb = 2 if hb < 65536 else 3
    return bytes(ecc_bits) + b.__len__().to_bytes(nb, "big") + b + sub(bytes(subc))


class Huffman16:
    """The CHD map's Huffman code: 16 symbols, at most 8 bits, MAME's canonical order"""

    def __init__(self, histo):
        freq = list(histo)
        while True:
            lens = self._lengths(freq)
            if max(lens) <= 8:
                break
            freq = [max(1, f // 2) if f else 0 for f in freq]
        self.lens = lens
        count = [0] * 33
        for l in lens:
            count[l] += 1
        count[0] = 0
        start, cur = [0] * 33, 0
        for l in range(32, 0, -1):
            nxt = (cur + count[l]) >> 1
            start[l] = cur
            cur = nxt
        self.codes = [0] * 16
        for s, l in enumerate(lens):
            if l:
                self.codes[s] = start[l]
                start[l] += 1

    @staticmethod
    def _lengths(freq):
        used = [(f, s) for s, f in enumerate(freq) if f]
        lens = [0] * 16
        if len(used) == 1:
            lens[used[0][1]] = 1
            return lens
        heap = [(f, i, [s]) for i, (f, s) in enumerate(used)]
        heapq.heapify(heap)
        k = 100
        while len(heap) > 1:
            f1, _, a = heapq.heappop(heap)
            f2, _, b = heapq.heappop(heap)
            for s in a + b:
                lens[s] += 1
            heapq.heappush(heap, (f1 + f2, k, a + b))
            k += 1
        return lens

    def export(self, bw):
        """code lengths, 4 bits each, with the RLE escape (1 = escape)"""
        i = 0
        while i < 16:
            v = self.lens[i]
            run = 1
            while i + run < 16 and self.lens[i + run] == v and run < 18:
                run += 1
            if v == 1:
                bw.put(1, 4)
                bw.put(1, 4)
                i += 1
            elif run >= 3:
                bw.put(1, 4)
                bw.put(v, 4)
                bw.put(run - 3, 4)
                i += run
            else:
                bw.put(v, 4)
                i += 1

    def put(self, bw, sym):
        bw.put(self.codes[sym], self.lens[sym])


class Bits:
    def __init__(self):
        self.out, self.acc, self.n = bytearray(), 0, 0

    def put(self, v, n):
        for k in range(n - 1, -1, -1):
            self.acc = (self.acc << 1) | ((v >> k) & 1)
            self.n += 1
            if self.n == 8:
                self.out.append(self.acc)
                self.acc, self.n = 0, 0

    def done(self):
        if self.n:
            self.out.append(self.acc << (8 - self.n))
        return bytes(self.out)


NONE, SELF, PARENT, RLE_SMALL, RLE_LARGE, SELF_0, SELF_1, PARENT_SELF, PARENT_0, PARENT_1 = 4, 5, 6, 7, 8, 9, 10, 11, 12, 13


def encode_map_v5(entries, hunk_bytes, unit_bytes, first_offset):
    """entries: list of (type 0-6, length, offset, crc) -> compressed map bytes"""
    # promote references to their short forms, like chdman does
    types = []
    last_self = last_parent = 0
    for n, (t, ln, off, crc) in enumerate(entries):
        if t == SELF:
            if off == last_self:
                t = SELF_0
            elif off == last_self + 1:
                t = SELF_1
            last_self = off
        elif t == PARENT:
            if off == n * hunk_bytes // unit_bytes:
                t = PARENT_SELF
            elif off == last_parent:
                t = PARENT_0
            elif off == last_parent + hunk_bytes // unit_bytes:
                t = PARENT_1
            last_parent = off
        types.append(t)
    # run-length code the types
    syms = []
    i = 0
    while i < len(types):
        run = 1
        while i + run < len(types) and types[i + run] == types[i]:
            run += 1
        syms.append(types[i])
        rest = run - 1
        while rest > 0:
            if rest < 3:
                syms += [types[i]] * rest
                rest = 0
            elif rest < 19:
                syms += [RLE_SMALL, rest - 3]
                rest = 0
            else:
                take = min(rest, 19 + 255)
                syms += [RLE_LARGE, (take - 19) >> 4, (take - 19) & 15]
                rest -= take
        i += run
    histo = [0] * 16
    for s in syms:
        histo[s] += 1
    huff = Huffman16(histo)
    lbits = max([ln for t, ln, o, c in entries if t < 4] + [0]).bit_length()
    sbits = max([o for t, ln, o, c in entries if t == SELF] + [0]).bit_length()
    pbits = max([o for t, ln, o, c in entries if t == PARENT] + [0]).bit_length()
    bw = Bits()
    huff.export(bw)
    for s in syms:
        huff.put(bw, s)
    raw = bytearray()
    for (t, ln, off, crc), pt in zip(entries, types):
        if t < 4:
            bw.put(ln, lbits)
            bw.put(crc, 16)
        elif t == NONE:
            bw.put(crc, 16)
        elif pt == SELF:
            bw.put(off, sbits)
        elif pt == PARENT:
            bw.put(off, pbits)
        raw += bytes([t]) + ln.to_bytes(3, "big") + off.to_bytes(6, "big") + (crc if t <= NONE else 0).to_bytes(2, "big")
    body = bw.done()
    head = struct.pack(">I", len(body)) + first_offset.to_bytes(6, "big") + struct.pack(">H", crc16(raw)) + bytes([lbits, sbits, pbits, 0])
    return head + body


CODECS = {}


def codec_fn(name, frames_per_hunk):
    if name == "zlib":
        return deflate
    if name == "lzma":
        return lzma_raw
    if name == "zstd":
        return zstd
    if name == "cdzl":
        return lambda h: cd_split(h, frames_per_hunk, deflate, deflate)
    if name == "cdlz":
        return lambda h: cd_split(h, frames_per_hunk, lzma_raw, deflate)
    if name == "cdzs":
        return lambda h: cd_split(h, frames_per_hunk, zstd, zstd)
    raise ValueError(name)


def write_metadata(f, metas, kind=b"CHT2"):
    """linked list of metadata entries; returns the first one's offset"""
    first = f.tell()
    for i, m in enumerate(metas):
        data = m.encode() + b"\0"
        here = f.tell()
        nxt = here + 16 + len(data) if i + 1 < len(metas) else 0
        f.write(kind + bytes([1]) + len(data).to_bytes(3, "big") + struct.pack(">Q", nxt) + data)
    return first if metas else 0


def write_chd_v5(path, frames, metas, codecs, parent=None, fph=8, consume=False):
    hb, unit = fph * FRAME, FRAME
    data = b"".join(frames)
    if consume:
        frames.clear()  # (a whole CD is big: don't keep two copies)
    logical = len(data)
    nh = -(-logical // hb)
    data = data.ljust(nh * hb, b"\0")
    view = memoryview(data)
    hunks = [view[i * hb:(i + 1) * hb] for i in range(nh)]
    funcs = []
    flac_cache = {}
    for c in codecs:
        if c in ("cdfl", "flac"):
            funcs.append(None)  # done in bulk below
        else:
            funcs.append(codec_fn(c, fph))
    # FLAC in bulk (one ffmpeg run): one FLAC frame per hunk. Only tried on hunks that
    # look like audio (no sector sync at the start); data never squeezes well with it.
    audio = [i for i, h in enumerate(hunks) if h[:12] != SYNC]
    if "cdfl" in codecs and audio:
        pcm = b"".join(b"".join(hunks[i][f * FRAME:f * FRAME + RAW] for f in range(fph)) for i in audio)
        fr = flac_frames(pcm, True, fph * RAW // 4)
        for k, i in enumerate(audio):
            subc = b"".join(hunks[i][f * FRAME + RAW:(f + 1) * FRAME] for f in range(fph))
            flac_cache[("cdfl", i)] = fr[k] + deflate(subc)
    if "flac" in codecs and audio:
        pcm = b"".join(hunks[i] for i in audio)
        fl = flac_frames(pcm, False, hb // 4)
        fb = flac_frames(pcm, True, hb // 4)
        for k, i in enumerate(audio):
            # (alternate the byte-order mark so both kinds get tested)
            flac_cache[("flac", i)] = (b"L" + fl[k]) if k % 2 == 0 else (b"B" + fb[k])
    parent_hunks = {}
    if parent:
        pdata = parent["data"]
        for i in range(len(pdata) // hb):
            parent_hunks.setdefault(pdata[i * hb:(i + 1) * hb], i)
    entries, blobs, seen = [], [], {}
    for i, h in enumerate(hunks):
        if parent and i * hb + hb <= len(parent["data"]) and parent["data"][i * hb:(i + 1) * hb] == h:
            entries.append((PARENT, 0, i * hb // unit, 0))
            continue
        if parent and h in parent_hunks:
            entries.append((PARENT, 0, parent_hunks[h] * hb // unit, 0))
            continue
        if h in seen:
            entries.append((SELF, 0, seen[h], 0))
            continue
        seen[h] = i
        best = None
        for k, c in enumerate(codecs):
            z = flac_cache.get((c, i)) if funcs[k] is None else funcs[k](h)
            if z is None:
                continue
            if best is None or len(z) < len(best[1]):
                best = (k, z)
        if best is None or len(best[1]) >= hb:
            entries.append((NONE, hb, 0, crc16(h)))
            blobs.append(h)
        else:
            entries.append((best[0], len(best[1]), 0, crc16(h)))
            blobs.append(best[1])
    with open(path, "wb") as f:
        f.write(bytes(124))
        first = f.tell()
        off = first
        fixed = []
        bi = 0
        for t, ln, o, crc in entries:
            if t <= NONE:
                fixed.append((t, ln, off, crc))
                f.write(blobs[bi])
                off += len(blobs[bi])
                bi += 1
            else:
                fixed.append((t, ln, o, crc))
        meta_off = write_metadata(f, metas)
        map_off = f.tell()
        f.write(encode_map_v5(fixed, hb, unit, first))
        sha1 = hashlib.sha1(data[:logical] + b"".join(m.encode() for m in metas)).digest()
        hdr = b"MComprHD" + struct.pack(">II", 124, 5)
        hdr += b"".join(tag(c.encode()) .to_bytes(4, "big") for c in codecs).ljust(16, b"\0")
        hdr += struct.pack(">QQQII", logical, map_off, meta_off, hb, unit)
        hdr += hashlib.sha1(data[:logical]).digest() + sha1 + (parent["sha1"] if parent else bytes(20))
        f.seek(0)
        f.write(hdr)
    return dict(data=data, sha1=sha1)


def write_chd_plain_v5(path, frames, metas, fph=8):
    """uncompressed v5: the map is one 4-byte hunk number per hunk"""
    hb = fph * FRAME
    data = b"".join(frames)
    logical = len(data)
    nh = -(-logical // hb)
    data = data.ljust(nh * hb, b"\0")
    with open(path, "wb") as f:
        f.write(bytes(124))
        meta_off = write_metadata(f, metas)
        map_off = f.tell()
        f.write(bytes(nh * 4))
        pos = -(-f.tell() // hb) * hb  # hunks sit at multiples of the hunk size
        f.write(bytes(pos - f.tell()))
        mp = bytearray()
        for i in range(nh):
            h = data[i * hb:(i + 1) * hb]
            if h == bytes(hb):
                mp += bytes(4)  # never written = zeros
                continue
            mp += struct.pack(">I", f.tell() // hb)
            f.write(h)
        f.seek(map_off)
        f.write(mp)
        f.seek(0)
        f.write(b"MComprHD" + struct.pack(">II", 124, 5) + bytes(16) + struct.pack(">QQQII", logical, map_off, meta_off, hb, FRAME) + bytes(60))


def write_chd_v34(path, frames, metas, version, fph=8):
    """old-style CHD: uncompressed 16-byte map entries, whole hunks raw-deflated"""
    hb = fph * FRAME
    data = b"".join(frames)
    logical = len(data)
    nh = -(-logical // hb)
    data = data.ljust(nh * hb, b"\0")
    hlen = 108 if version == 4 else 120
    with open(path, "wb") as f:
        f.write(bytes(hlen + nh * 16))
        ents, seen = [], {}
        for i in range(nh):
            h = data[i * hb:(i + 1) * hb]
            crc = zlib.crc32(h)
            if h[:8] * (hb // 8) == h:
                ents.append((struct.unpack(">Q", h[:8])[0], crc, 0, 3))  # "mini": 8 bytes repeated
            elif h in seen:
                ents.append((seen[h], 0, 0, 4))
            else:
                seen[h] = i
                z = deflate(h)
                if len(z) < hb:
                    ents.append((f.tell(), crc, len(z), 1))
                    f.write(z)
                else:
                    ents.append((f.tell(), crc, hb, 2))
                    f.write(h)
        meta_off = write_metadata(f, metas, b"CHT2" if version == 4 else b"CHTR")
        f.seek(hlen)
        for off, crc, ln, t in ents:
            f.write(struct.pack(">QIH", off, crc, ln & 0xFFFF) + bytes([ln >> 16, t]))
        f.seek(0)
        if version == 4:
            f.write(b"MComprHD" + struct.pack(">IIIIIQQI", 108, 4, 0, 1, nh, logical, meta_off, hb) + bytes(60))
        else:
            f.write(b"MComprHD" + struct.pack(">IIIIIQQ", 120, 3, 0, 1, nh, logical, meta_off) + bytes(32) + struct.pack(">I", hb) + bytes(40))


# =========================================================================================
# PBP
# =========================================================================================
def sfo(title):
    keys = [(b"CATEGORY", b"ME\0\0"), (b"DISC_ID", b"SLUS99999\0"), (b"TITLE", title.encode() + b"\0")]
    keytab, datatab, ents = b"", b"", b""
    for k, v in keys:
        ln = len(v)
        mx = (ln + 3) & ~3
        ents += struct.pack("<HHIII", len(keytab), 0x0204, ln, mx, len(datatab))
        keytab += k + b"\0"
        datatab += v.ljust(mx, b"\0")
    keytab = keytab.ljust((len(keytab) + 3) & ~3, b"\0")
    kstart = 20 + len(ents)
    return b"\0PSF" + struct.pack("<IIII", 0x0101, kstart, kstart + len(keytab), len(keys)) + ents + keytab + datatab


def psisoimg(read, n, tracks):
    head = bytearray(0x100000)
    head[0:12] = b"PSISOIMG0000"
    head[0x400:0x40B] = b"_SLUS_99999"
    toc = bytearray()
    ctl = lambda t: 0x01 if t["kind"] == "AUDIO" else 0x41

    def ent(c, point, lba):
        t = lba + 150
        return bytes([c, 0, point, 0, 0, 0, 0, bcd(t // 4500), bcd(t // 75 % 60), bcd(t % 75)])

    toc += bytes([0x41, 0, 0xA0, 0, 0, 0, 0, bcd(tracks[0]["num"]), 0x20, 0])
    toc += bytes([ctl(tracks[-1]), 0, 0xA1, 0, 0, 0, 0, bcd(tracks[-1]["num"]), 0, 0])
    toc += ent(0x41, 0xA2, n)
    for t in tracks:
        toc += ent(ctl(t), bcd(t["num"]), t["index1"])
    head[0x800:0x800 + len(toc)] = toc
    blocks = []
    off = 0
    for b in range(-(-n // 16)):
        raw = b"".join(read(l) for l in range(b * 16, min(n, b * 16 + 16)))
        z = deflate(raw)
        if len(z) >= 0x9300 or len(raw) == 0x9300 and len(z) >= len(raw):
            z = raw.ljust(0x9300, b"\0")  # stored as-is
        head[0x4000 + b * 32:0x4000 + b * 32 + 6] = struct.pack("<IH", off, len(z))
        blocks.append(z)
        off += len(z)
    struct.pack_into("<I", head, 12, 0x100000 + off)
    return bytes(head) + b"".join(blocks)


def write_pbp(path, discs, title, fake=None):
    """discs: list of (read, n, tracks). fake: 'encrypted' or 'psp' for error tests."""
    sf = sfo(title)
    psp = b"~PSP" + bytes(60)
    if fake == "encrypted":
        psar = bytearray(b"PSISOIMG0000".ljust(0x400, b"\0") + b"\0PGD" + bytes(0x10000))
    elif fake == "psp":
        psar = b"NPUMDIMG" + bytes(0x1000)
    elif len(discs) == 1:
        psar = psisoimg(*discs[0])
    else:
        psar = bytearray(b"PSTITLEIMG000000".ljust(0x8000, b"\0"))
        imgs = [psisoimg(*d) for d in discs]
        at = len(psar)
        for i, im in enumerate(imgs):
            struct.pack_into("<I", psar, 0x200 + i * 4, at)
            at += len(im)
        psar = bytes(psar) + b"".join(imgs)
    off_sfo = 0x28
    off_psp = off_sfo + len(sf)
    off_psar = (off_psp + len(psp) + 15) & ~15
    hdr = b"\0PBP" + struct.pack("<I", 0x10000) + struct.pack("<8I", off_sfo, off_psp, off_psp, off_psp, off_psp, off_psp, off_psp, off_psar)
    with open(path, "wb") as f:
        f.write(hdr + sf + psp)
        f.write(bytes(off_psar - f.tell()))
        f.write(psar)


# =========================================================================================
def make(out, exe):
    os.makedirs(out, exist_ok=True)
    if exe is None:
        # a do-nothing PS-EXE (jr ra) so the disc is complete
        exe = b"PS-X EXE".ljust(16, b"\0") + struct.pack("<IIIII", 0x80010000, 0, 0x80010000, 0x800, 0) + bytes(0x800 - 36)
        exe += struct.pack("<II", 0x03E00008, 0).ljust(0x800, b"\0")
    print("building the test discs...")
    s1, t1 = build_ps1_disc(b"PSXP_TEST", exe, 11)
    s2, t2 = build_ps1_disc(b"PSXP_TEST_DISC_2", exe, 22, audio=False)
    sm, tm = build_ps1_disc(b"PSXP_MODE1", b"", 33, audio=False, mode1_disc=True)
    write_cue(out, "test", s1, t1)
    write_cue(out, "disc2", s2, t2)
    write_cue(out, "mode1", sm, tm)
    r1, r2, rm = (lambda l: s1[l]), (lambda l: s2[l]), (lambda l: sm[l])
    # .iso: just the 2048 data bytes of the data track
    with open(os.path.join(out, "test.iso"), "wb") as f:
        for s in s1[:t1[0]["end"]]:
            f.write(s[24:2072])
    with open(os.path.join(out, "mode1.iso"), "wb") as f:
        for s in sm:
            f.write(s[16:2064])
    with open(os.path.join(out, "raw2352.iso"), "wb") as f:
        for s in s1[:t1[0]["end"]]:
            f.write(s)
    # CHDs
    fr, meta = chd_frames(r1, t1)
    for codecs in [["cdlz"], ["cdzl"], ["cdzs"], ["cdfl"], ["cdlz", "cdzl", "cdfl"], ["zlib"], ["lzma"], ["zstd"], ["flac"], ["cdzs", "cdzl", "zstd", "flac"]]:
        name = "test_" + "_".join(codecs) + ".chd"
        print("  " + name)
        write_chd_v5(os.path.join(out, name), fr, meta, codecs)
    write_chd_plain_v5(os.path.join(out, "test_plain.chd"), fr, meta)
    write_chd_v34(os.path.join(out, "test_v4.chd"), fr, meta, 4)
    write_chd_v34(os.path.join(out, "test_v3.chd"), fr, [m.split(" PREGAP")[0] for m in meta], 3)
    fr_np, meta_np = chd_frames(r1, t1, store_pregaps=False)
    write_chd_v5(os.path.join(out, "test_nopregap.chd"), fr_np, meta_np, ["cdlz", "cdzl"])
    fm, mm = chd_frames(rm, tm)
    write_chd_v5(os.path.join(out, "mode1_cdlz.chd"), fm, mm, ["cdlz", "cdzl"])
    # parent + child: the child changes one file sector and points at the parent for the rest
    os.makedirs(os.path.join(out, "family"), exist_ok=True)
    os.makedirs(os.path.join(out, "orphan"), exist_ok=True)
    par = write_chd_v5(os.path.join(out, "family", "parent.chd"), fr, meta, ["cdlz", "cdzl"])
    s_child = list(s1)
    s_child[30] = form1(30, b"CHANGED IN THE CHILD " * 50)
    write_cue(out, "child", s_child, t1)
    fc, mc = chd_frames(lambda l: s_child[l], t1)
    write_chd_v5(os.path.join(out, "family", "child.chd"), fc, mc, ["cdlz", "cdzl"], parent=par)
    shutil.copy(os.path.join(out, "family", "child.chd"), os.path.join(out, "orphan", "child.chd"))
    fd, md = chd_frames(r2, t2)
    write_chd_v5(os.path.join(out, "disc2.chd"), fd, md, ["cdlz", "cdzl", "cdfl"])
    # PBPs
    print("  pbp")
    write_pbp(os.path.join(out, "test.pbp"), [(r1, len(s1), t1)], "PSXP Test Disc")
    write_pbp(os.path.join(out, "multi.pbp"), [(r1, len(s1), t1), (r2, len(s2), t2)], "PSXP Two Discs")
    write_pbp(os.path.join(out, "encrypted.pbp"), [], "Encrypted", fake="encrypted")
    write_pbp(os.path.join(out, "pspgame.pbp"), [], "PSP Game", fake="psp")
    # an .m3u for a two-disc game, with comments and a sub-folder
    os.makedirs(os.path.join(out, "sub"), exist_ok=True)
    shutil.copy(os.path.join(out, "disc2.chd"), os.path.join(out, "sub", "disc2.chd"))
    open(os.path.join(out, "game.m3u"), "w").write("# PSXP test game\n\ntest.cue\nsub/disc2.chd\n")
    print("done:", out)


def convert(cue, out, what):
    """what: "pbp", "iso", or a comma-separated CHD codec list like "cdlz,cdzl,cdfl" """
    os.makedirs(out, exist_ok=True)
    read, n, tracks = read_cue(cue)
    name = os.path.splitext(os.path.basename(cue))[0]
    if what == "pbp":
        print("writing", name + ".pbp ...")
        write_pbp(os.path.join(out, name + ".pbp"), [(read, n, tracks)], name)
    elif what == "iso":
        # just the 2048 data bytes of each sector of the first (data) track
        print("writing", name + ".iso ...")
        with open(os.path.join(out, name + ".iso"), "wb") as f:
            for lba in range(tracks[0]["end"]):
                s = read(lba)
                f.write(s[16:2064] if s[15] == 1 else s[24:2072])
    else:
        codecs = what.split(",")
        fr, meta = chd_frames(read, tracks)
        path = os.path.join(out, name + "_" + "_".join(codecs) + ".chd")
        print("writing", path, "...")
        write_chd_v5(path, fr, meta, codecs, consume=True)
    print("done")


if __name__ == "__main__":
    if len(sys.argv) >= 3 and sys.argv[1] == "make":
        if not zstandard:
            raise SystemExit("needs the 'zstandard' package (Blender's Python has it)")
        make(sys.argv[2], open(sys.argv[3], "rb").read() if len(sys.argv) > 3 else None)
    elif len(sys.argv) in (4, 5) and sys.argv[1] == "convert":
        convert(sys.argv[2], sys.argv[3], sys.argv[4] if len(sys.argv) == 5 else "cdlz,cdzl,cdfl")
    else:
        print(__doc__)
