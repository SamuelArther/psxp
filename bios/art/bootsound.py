"""PSXP boot sound: composed here, then packed into the PS1 sound chip's own format (SPU ADPCM)
so the emulated SPU plays it, exactly like a real PS1 would.

Our own sound, in the spirit of a console start-up: a low rumble that swells up, a burst of
bright shimmering bells climbing up, then a big warm chord (D major with a 9th and a 7th)
that rings out and fades.

Usage: python bootsound.py [preview.wav]   ->  writes bootsound.adpcm (22,050 Hz mono)
"""
import math
import random
import struct
import sys
import wave

RATE = 22050
LEN = 5.3
N = int(RATE * LEN)
random.seed(2026)


def note(name):
    """'D3' -> Hz"""
    names = {'C': -9, 'C#': -8, 'D': -7, 'D#': -6, 'E': -5, 'F': -4, 'F#': -3, 'G': -2, 'G#': -1, 'A': 0, 'A#': 1, 'B': 2}
    return 440.0 * 2 ** ((names[name[:-1]] + (int(name[-1]) - 4) * 12) / 12)


def compose():
    out = [0.0] * N
    # 1) rumble: dark noise + a low sine, swelling in then out (0 - 2.0 s)
    lp = 0.0
    for i in range(int(2.0 * RATE)):
        t = i / RATE
        env = math.sin(math.pi * min(1, t / 2.0)) ** 2
        lp += (random.uniform(-1, 1) - lp) * 0.02
        out[i] += env * (lp * 1.6 + 0.35 * math.sin(2 * math.pi * note('D1') * t * (1 + 0.15 * t)))
    # 2) shimmer: little bells climbing up (0.75 - 2.2 s)
    bells = ['A5', 'D6', 'E6', 'F#6', 'A6', 'C#7', 'D7', 'E7', 'F#7', 'A7']
    for k, b in enumerate(bells):
        start = 0.75 + k * 0.095
        f = note(b)
        for i in range(int(1.4 * RATE)):
            j = int(start * RATE) + i
            if j >= N: break
            t = i / RATE
            env = math.exp(-t * 3.2) * min(1, t / 0.004)
            v = math.sin(2 * math.pi * f * t) + 0.35 * math.sin(2 * math.pi * f * 2.76 * t) * math.exp(-t * 6)
            out[j] += 0.11 * env * v
    # 3) the chord: warm, slightly detuned pads (1.7 s to the end)
    chord = ['D3', 'A3', 'D4', 'F#4', 'C#5', 'E5']
    start = int(1.7 * RATE)
    for n in chord:
        f = note(n)
        for det in (-0.004, 0.0, 0.0045):
            ff = f * (1 + det)
            ph = random.random() * 6.28
            for i in range(N - start):
                t = i / RATE
                env = min(1, t / 0.18) * math.exp(-t * 0.62)
                v = 0.0
                for h in range(1, 7):
                    v += math.sin(ph + 2 * math.pi * ff * h * t) / h ** 1.6
                out[start + i] += 0.055 * env * v
    # a touch of room: a few soft echoes
    for d, g in ((0.083, 0.28), (0.131, 0.2), (0.197, 0.14), (0.281, 0.09)):
        k = int(d * RATE)
        for i in range(N - 1, k - 1, -1):
            out[i] += out[i - k] * g
    # fade the very end to silence and normalise
    for i in range(int(0.4 * RATE)):
        out[N - 1 - i] *= i / (0.4 * RATE)
    peak = max(abs(v) for v in out)
    return [int(v / peak * 0.85 * 32767) for v in out]


def compose_chime():
    """Screen 2's chime: three quick bright bells climbing up over a soft glow, about 3 s."""
    n = int(RATE * 3.0)
    out = [0.0] * n
    for k, b in enumerate(['D6', 'F#6', 'A6', 'D7']):
        start = int((0.0 + k * 0.07) * RATE)
        f = note(b)
        for i in range(n - start):
            t = i / RATE
            env = math.exp(-t * 2.4) * min(1, t / 0.003)
            v = math.sin(2 * math.pi * f * t) + 0.4 * math.sin(2 * math.pi * f * 3.01 * t) * math.exp(-t * 5)
            out[start + i] += (0.16 - 0.02 * k) * env * v
    for nn in ('D4', 'A4', 'F#5'):
        f = note(nn)
        for i in range(n):
            t = i / RATE
            env = min(1, t / 0.12) * math.exp(-t * 1.3)
            out[i] += 0.07 * env * (math.sin(2 * math.pi * f * t) + 0.3 * math.sin(4 * math.pi * f * t))
    for d, g in ((0.09, 0.3), (0.17, 0.18), (0.26, 0.1)):
        k = int(d * RATE)
        for i in range(n - 1, k - 1, -1):
            out[i] += out[i - k] * g
    for i in range(int(0.3 * RATE)):
        out[n - 1 - i] *= i / (0.3 * RATE)
    peak = max(abs(v) for v in out)
    return [int(v / peak * 0.8 * 32767) for v in out]


# ---------------- SPU ADPCM encoder ----------------
FILT = [(0, 0), (60, 0), (115, -52), (98, -55), (122, -60)]


def encode_block(s, st):
    """28 samples -> 16-byte SPU ADPCM block. Tries every filter + shift, keeps the best."""
    best = None
    for f, (k0, k1) in enumerate(FILT):
        for shift in range(13):
            o1, o2 = st
            err, nibs = 0, []
            for x in s:
                pred = (o1 * k0 + o2 * k1 + 32) >> 6
                d = x - pred
                q = max(-8, min(7, int(round(d / (1 << (12 - shift))))))
                # decode exactly like the hardware to keep encoder and decoder in step
                y = ((q << 12) >> shift) + pred
                y = max(-32768, min(32767, y))
                err += (x - y) ** 2
                if best and err >= best[0]: break
                nibs.append(q & 15)
                o2, o1 = o1, y
            else:
                if not best or err < best[0]:
                    best = (err, f, shift, nibs, (o1, o2))
    _, f, shift, nibs, st2 = best
    data = bytes([shift | (f << 4), 0]) + bytes(nibs[i] | (nibs[i + 1] << 4) for i in range(0, 28, 2))
    return data, st2


def encode(samples):
    samples = samples + [0] * (-len(samples) % 28)
    out, st = bytearray(), (0, 0)
    for i in range(0, len(samples), 28):
        blk, st = encode_block(samples[i:i + 28], st)
        out += blk
    # one silent block at the end with the "end" flag (no repeat: the voice stops)
    out += bytes([0, 1]) + bytes(14)
    out[1] = 0x04                                       # first block: loop start (harmless)
    return bytes(out)


def decode(adpcm):
    """for checking: decode like the SPU does"""
    o1 = o2 = 0
    res = []
    for b in range(0, len(adpcm), 16):
        shift = adpcm[b] & 15; k0, k1 = FILT[min(4, adpcm[b] >> 4)]
        for i in range(28):
            nib = (adpcm[b + 2 + i // 2] >> ((i & 1) * 4)) & 15
            q = nib - 16 if nib >= 8 else nib
            y = max(-32768, min(32767, ((q << 12) >> shift) + ((o1 * k0 + o2 * k1 + 32) >> 6)))
            res.append(y); o2, o1 = o1, y
    return res


if __name__ == '__main__':
    chime = encode(compose_chime())
    open('bootchime.adpcm', 'wb').write(chime)
    print(f'bootchime.adpcm: {len(chime)} bytes')
    pcm = compose()
    adpcm = encode(pcm)
    open('bootsound.adpcm', 'wb').write(adpcm)
    back = decode(adpcm)
    snr = 10 * math.log10(sum(x * x for x in pcm) / max(1, sum((a - b) ** 2 for a, b in zip(pcm, back))))
    print(f'bootsound.adpcm: {len(adpcm)} bytes, {len(pcm) / RATE:.2f} s, ADPCM SNR {snr:.1f} dB')
    if len(sys.argv) > 1:
        w = wave.open(sys.argv[1], 'wb'); w.setnchannels(1); w.setsampwidth(2); w.setframerate(RATE)
        w.writeframes(struct.pack('<%dh' % len(back), *back)); w.close()
