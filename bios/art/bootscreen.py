"""PSXP boot screen generator.

Makes the boot screen as a list of real PS1 GPU commands (the same words a PS1 program
sends to the graphics chip), plus a tiny PS-EXE that plays them, so the screen is drawn
by the emulated PS1 itself at real PS1 quality (640x480, Gouraud polygons, 15-bit texture).

The design (by Samuel): "PSXP" on top, a CPU chip tilted 45 degrees like a diamond in the
middle (shaded red->orange->yellow, gold pins on all 4 sides, a pin-1 dot), and
"© fROM0, Samuel Arther 2026" underneath, text in dark navy, on a light grey background.
Font: Zilla Slab Bold (SIL Open Font License, see OFL.txt), stretched wide.

Usage: python bootscreen.py out.exe            (the prototype, as a test PS-EXE)
       python bootscreen.py --rom out.bin      (the data the PSXP BIOS plays at power-on)
"""
import math
import struct
import sys
from PIL import Image, ImageDraw, ImageFont

W, H = 640, 480
CX, CY = 320, 240          # chip centre
R = 118                    # chip body: centre to corner
PIN_LEN = 13
PINS = 11                  # pins per side
BG = (176, 176, 176)
NAVY = (0, 30, 80)
HILITE = (255, 214, 150)   # the bright edge under engraved letters
TOP_COL = (236, 176, 0)    # top + bottom corners (yellow)
SIDE_COL = (168, 8, 8)     # left + right corners (red)
MID_COL = (222, 96, 0)     # centre (orange)
TEX_X, TEX_Y = 640, 0      # where the letter texture lives in VRAM (off-screen)

FONT = 'ZillaSlab-Bold.ttf'
SOUND_ADPCM = 'bootsound.adpcm'     # made by bootsound.py
CHIME_ADPCM = 'bootchime.adpcm'     # screen 2's chime, also made by bootsound.py
SOUND_FRAMES = 318                  # how long the sound lasts, in frames (5.3 s)


def text_bitmap(text, size, stretch):
    """Render text 1-bit (hard pixels, like real PS1 art), stretched wider."""
    f = ImageFont.truetype(FONT, size)
    l, t, r, b = f.getbbox(text)
    im = Image.new('L', (r - l + 2, b - t + 2), 0)
    ImageDraw.Draw(im).text((1 - l, 1 - t), text, font=f, fill=255)
    im = im.resize((round(im.width * stretch), im.height), Image.LANCZOS)
    return im.point(lambda v: 255 if v >= 128 else 0)


def rgb15(r, g, b):
    return (r >> 3) | ((g >> 3) << 5) | ((b >> 3) << 10)


def col(c, k=1.0):
    return (int(c[0] * k) & 0xff) | ((int(c[1] * k) & 0xff) << 8) | ((int(c[2] * k) & 0xff) << 16)


def xy(x, y):
    return (int(round(x)) & 0xffff) | ((int(round(y)) & 0xffff) << 16)


def rot(x, y):
    """chip space (axis-aligned square) -> screen (tilted 45 degrees)"""
    a = math.radians(45)
    return CX + x * math.cos(a) - y * math.sin(a), CY + x * math.sin(a) + y * math.cos(a)


def scene(k, tex):
    """GPU commands for one frame at brightness k (0..1)."""
    out = []
    # draw mode: texpage at TEX_X (15-bit), allow drawing to the displayed area, dithering on
    out += [0xE1000000 | (TEX_X // 64) | (2 << 7) | (1 << 9) | (1 << 10)]
    out += [0xE3000000, 0xE4000000 | (479 << 10) | 639, 0xE5000000]
    out += [0x02000000 | col(BG, k), 0, xy(W, H)]                      # background
    s = R / math.sqrt(2)                                               # half side of the square body
    # pins: little gold quads sticking out of each side
    for side in range(4):
        for i in range(PINS):
            t = (i + 0.5) / PINS * 2 - 1
            along, w = t * s * 0.86, s * 0.05
            pts = [(along - w, -s), (along + w, -s), (along - w, -s - PIN_LEN), (along + w, -s - PIN_LEN)]
            pts = [(-y, x) if side == 1 else (-x, -y) if side == 2 else (y, -x) if side == 3 else (x, y) for x, y in pts]
            sp = [rot(x, y) for x, y in pts]
            out += [0x3A000000 | col((232, 186, 64), k), xy(*sp[0]), col((232, 186, 64), k), xy(*sp[1]),
                    col((130, 92, 20), k), xy(*sp[2]), col((130, 92, 20), k), xy(*sp[3])]
    # body: 4 Gouraud triangles from the centre so the middle can be orange
    corners = [(0, -R, TOP_COL), (R, 0, SIDE_COL), (0, R, TOP_COL), (-R, 0, SIDE_COL)]
    for i in range(4):
        a, b = corners[i], corners[(i + 1) % 4]
        out += [0x30000000 | col(MID_COL, k), xy(CX, CY), col(a[2], k), xy(CX + a[0], CY + a[1]), col(b[2], k), xy(CX + b[0], CY + b[1])]
    # pin-1 dot near the top corner: a small octagon, a bit darker than the body there
    dx, dy = CX, CY - R + 28
    for i in range(8):
        a1, a2 = math.radians(i * 45), math.radians((i + 1) * 45)
        out += [0x20000000 | col((150, 80, 0), k), xy(dx, dy), xy(dx + 7 * math.cos(a1), dy + 7 * math.sin(a1)), xy(dx + 7 * math.cos(a2), dy + 7 * math.sin(a2))]
    out += text_cmds(tex, k)
    return out


def text_cmds(tex, k):
    """Textured rectangles for each piece of text, each tinted its own colour."""
    out = []
    for (u, v, w, h, x, y, c) in tex:
        m = tuple(min(255, int(ch * 128 / 248)) for ch in c)           # white texels x this = the colour
        out += [0x64000000 | col(m, k), xy(x, y), (u & 0xff) | ((v & 0xff) << 8), xy(w, h)]
    return out


# ---------------- screen 2 (shows when a game disc is in): the real-looking chip ----------------
CHIP2_Y = 178
CHIP2_HALF = 96
BODY_TOP, BODY_BOT = (70, 70, 76), (38, 38, 42)     # black epoxy package, a little shine on top
ENGRAVE = (26, 26, 30)                               # laser marking: a darker shade of the body
PS_COLOURS = [(222, 34, 44), (242, 186, 0), (0, 166, 120), (40, 96, 206)]


def scene2(k, tex):
    out = [0xE1000000 | (TEX_X // 64) | (2 << 7) | (1 << 9) | (1 << 10)]
    out += [0xE3000000, 0xE4000000 | (479 << 10) | 639, 0xE5000000]
    out += [0x02000000, 0, xy(W, H)]                                   # black
    cx, cy, hs = CX, CHIP2_Y, CHIP2_HALF
    # silver pins on all four sides
    n, plen = 16, 15
    for side in range(4):
        for i in range(n):
            t = (i + 0.5) / n * 2 - 1
            a, w = t * hs * 0.88, hs * 0.028
            pts = [(a - w, -hs), (a + w, -hs), (a - w, -hs - plen), (a + w, -hs - plen)]
            pts = [(-y, x) if side == 1 else (-x, -y) if side == 2 else (y, -x) if side == 3 else (x, y) for x, y in pts]
            sp = [(cx + x, cy + y) for x, y in pts]
            out += [0x3A000000 | col((206, 206, 212), k), xy(*sp[0]), col((206, 206, 212), k), xy(*sp[1]),
                    col((110, 110, 116), k), xy(*sp[2]), col((110, 110, 116), k), xy(*sp[3])]
    # the body, shaded from the top down
    out += [0x38000000 | col(BODY_TOP, k), xy(cx - hs, cy - hs), col(BODY_TOP, k), xy(cx + hs, cy - hs),
            col(BODY_BOT, k), xy(cx - hs, cy + hs), col(BODY_BOT, k), xy(cx + hs, cy + hs)]
    # pin-1 dimple in the corner
    dx, dy = cx - hs + 18, cy - hs + 18
    for i in range(8):
        a1, a2 = math.radians(i * 45), math.radians((i + 1) * 45)
        out += [0x20000000 | col((30, 30, 33), k), xy(dx, dy), xy(dx + 6 * math.cos(a1), dy + 6 * math.sin(a1)), xy(dx + 6 * math.cos(a2), dy + 6 * math.sin(a2))]
    out += text_cmds(tex, k)
    return out


def letters(bm):
    """split a word bitmap into its letters (columns with no ink between them)"""
    cols = [any(bm.getpixel((x, y)) for y in range(bm.height)) for x in range(bm.width)]
    runs, start = [], None
    for x, on in enumerate(cols + [False]):
        if on and start is None: start = x
        if not on and start is not None: runs.append((start, x)); start = None
    return runs


def assets():
    """The letter texture and where each piece of text goes on screens 1 and 2."""
    # every piece of text, stacked into one texture (white letters, 0 = see-through)
    pieces = {
        'title': text_bitmap('PSXP', 54, 1.5),
        'credit': text_bitmap('© fROM0, Samuel Arther 2026', 19, 1.0),
        'mark1': text_bitmap('PSXP', 30, 1.3),
        'mark2': text_bitmap('R3000A · 33.8688MHz', 15, 1.0),
        'mark3': text_bitmap('PSX-CPU-01  2026', 15, 1.0),
        'logo': text_bitmap('PSXP', 58, 1.5),
        'name': text_bitmap('PSXperience', 24, 1.1),
    }
    tw = max(b.width for b in pieces.values())
    tw += tw % 2                       # VRAM uploads go in pairs of pixels
    assert tw <= 256, tw
    th = sum(b.height for b in pieces.values())
    assert th <= 256, th
    tex = Image.new('L', (tw, th), 0)
    at = {}
    v = 0
    for name, b in pieces.items():
        tex.paste(b, (0, v)); at[name] = v; v += b.height
    px = [rgb15(255, 255, 255) if tex.getpixel((x, y)) else 0 for y in range(th) for x in range(tw)]
    words = [px[i] | (px[i + 1] << 16) for i in range(0, len(px), 2)]

    def put(name, y, colour, x=None):
        b = pieces[name]
        return (0, at[name], b.width, b.height, CX - b.width // 2 if x is None else x, y, colour)

    # screen 1: same spots as the classic screen, the name above the diamond, the credit below it
    placed = [put('title', 98 - pieces['title'].height, NAVY), put('credit', 388, NAVY)]
    # screen 2: the laser marking on the chip, then PSXP in four colours and the full name
    my = CHIP2_Y - 34
    placed2 = [put('mark1', my, ENGRAVE), put('mark2', my + pieces['mark1'].height + 10, ENGRAVE),
               put('mark3', my + pieces['mark1'].height + pieces['mark2'].height + 16, ENGRAVE)]
    logo = pieces['logo']
    lx = CX - logo.width // 2
    for (a, b), c in zip(letters(logo), PS_COLOURS):
        placed2.append((a, at['logo'], b - a, logo.height, lx + a, 318, c))
    placed2.append(put('name', 318 + logo.height + 14, (235, 235, 235)))

    return tw, th, words, placed, placed2


def build(data_addr, sample, chime_offset):
    """data_addr: where the stream itself will sit in RAM (the sound data goes right after it)."""
    tw, th, words, placed, placed2 = assets()
    stream = []
    def gp1(v): stream.extend([0x40000000, v])
    def gp0(ws): stream.extend([len(ws)] + ws)
    def wait(n): stream.extend([0x80000000 | n])
    gp1(0x00000000)                                   # reset GPU
    gp1(0x08000027)                                   # 640x480 interlaced, NTSC, 15-bit
    gp1(0x05000000)                                   # display starts at VRAM 0,0
    gp1(0x06000000 | 0x260 | (0xC60 << 12))           # horizontal display range
    gp1(0x07000000 | 0x10 | (0x100 << 10))            # vertical display range
    gp0([0xA0000000, xy(TEX_X, TEX_Y), xy(tw, th)] + words)   # upload the letters
    def w16(addr, v): stream.extend([0xC1000000, addr, v & 0xffff])
    def w32(addr, v): stream.extend([0xC2000000, addr, v & 0xffffffff])
    gp0(scene(0, placed)); gp1(0x03000000)           # black frame, then display on

    # ---- sound: copy our boot sound into SPU RAM with DMA, then play it on voices 0 (left) and 1 (right)
    SPU = 0x1F801C00
    SPU_ADDR = 0x1000                                  # after the SPU's capture buffers
    w16(0x1F801DAA, 0xC000)                           # SPU on, unmuted
    w16(0x1F801D80, 0x3FFF); w16(0x1F801D82, 0x3FFF) # main volume
    w16(0x1F801DA6, SPU_ADDR // 8)                    # where the transfer goes
    w16(0x1F801DAA, 0xC020)                           # transfer mode: DMA write
    w32(0x1F8010F0, 0x076D4321)                       # DMA control: switch channel 4 (SPU) on
    stream.extend([0xC2000000, 0x1F8010C0, 0])        # DMA4 address (patched)
    madr_at = len(stream) - 1
    blocks = (len(sample) + 63) // 64
    w32(0x1F8010C4, (blocks << 16) | 16)              # 16 words per block
    w32(0x1F8010C8, 0x01000201)                       # start: RAM -> SPU, block mode
    w16(0x1F801DAA, 0xC000)                           # transfer mode back to "stop"
    for v, (vl, vr) in enumerate([(0x3FFF, 0), (0, 0x3FFF)]):
        b = SPU + v * 16
        w16(b + 0, vl); w16(b + 2, vr)
        w16(b + 4, 0x0800)                            # pitch: 22050 Hz
        w16(b + 6, SPU_ADDR // 8)                     # sample start
        w16(b + 8, 0x000F); w16(b + 10, 0x1FC0)       # envelope: instant attack, hold full volume
    w16(0x1F801D88, 0x0003)                           # key on voices 0 + 1

    hold = SOUND_FRAMES - 80
    frames = [i / 40 for i in range(41)] + [1.0] * hold + [1 - i / 40 for i in range(41)]
    for k in frames:
        gp0(scene(k, placed)); wait(1)
    # screen 2 (on a real boot this one only shows when there's a game disc in)
    gp0(scene2(0, placed2)); wait(20)
    # the chime on voices 2 (left) and 3 (right)
    for v, (vl, vr) in ((2, (0x3FFF, 0)), (3, (0, 0x3FFF))):
        b = SPU + v * 16
        w16(b + 0, vl); w16(b + 2, vr); w16(b + 4, 0x0800)
        w16(b + 6, (SPU_ADDR + chime_offset) // 8)
        w16(b + 8, 0x000F); w16(b + 10, 0x1FC0)
    w16(0x1F801D88, 0x000C)                           # key on voices 2 + 3
    for k in [i / 30 for i in range(31)] + [1.0] * 150 + [1 - i / 30 for i in range(31)]:
        gp0(scene2(k, placed2)); wait(1)
    stream.append(0xC0000000)                         # end
    stream[madr_at] = data_addr + 4 * len(stream)     # the sound sits right after the stream
    return stream


# ---------------- a tiny PS1 program that plays the command stream ----------------
REG = {'zero': 0, 't0': 8, 't1': 9, 't2': 10, 't3': 11, 't4': 12, 't5': 13, 't6': 14, 't7': 15}

def I(op, rs, rt, imm): return (op << 26) | (REG[rs] << 21) | (REG[rt] << 16) | (imm & 0xffff)
def Rt(rs, rt, rd, sa, fn): return (REG[rs] << 21) | (REG[rt] << 16) | (REG[rd] << 11) | (sa << 6) | fn


def program(data_addr):
    # labels are word indexes; branches are patched below
    code, labels, fix = [], {}, []
    def L(n): labels[n] = len(code)
    def beq(rs, rt, lab): fix.append((len(code), 'b', lab)); code.append(I(4, rs, rt, 0))
    def j(lab): fix.append((len(code), 'j', lab)); code.append(2 << 26)
    nop = 0
    code.append(0x40806000)                                           # mtc0 zero, SR (interrupts off)
    code.append(I(0x0f, 'zero', 't0', 0x1f80))                       # t0 = 0x1f800000
    code.append(I(0x0f, 'zero', 't1', data_addr >> 16))
    code.append(I(0x0d, 't1', 't1', data_addr & 0xffff))             # t1 = data
    code.append(I(0x2b, 't0', 'zero', 0x1070))                        # I_STAT = 0: clear old interrupts
    L('loop')
    code.append(I(0x23, 't1', 't2', 0)); code.append(I(0x09, 't1', 't1', 4))
    code.append(Rt('zero', 't2', 't3', 24, 0x02))                     # t3 = kind (top byte)
    code.append(I(0x0f, 'zero', 't4', 0x00ff)); code.append(I(0x0d, 't4', 't4', 0xffff))
    code.append(Rt('t2', 't4', 't5', 0, 0x24))                        # t5 = count
    beq('t3', 'zero', 'gp0'); code.append(I(0x09, 'zero', 't6', 0x40))
    beq('t3', 't6', 'gp1'); code.append(I(0x09, 'zero', 't6', 0x80))
    beq('t3', 't6', 'wait'); code.append(I(0x09, 'zero', 't6', 0xC1))
    beq('t3', 't6', 'w16'); code.append(I(0x09, 'zero', 't6', 0xC2))
    beq('t3', 't6', 'w32'); code.append(nop)
    L('end'); j('end'); code.append(nop)
    L('gp0'); beq('t5', 'zero', 'loop'); code.append(nop)
    code.append(I(0x23, 't1', 't7', 0)); code.append(I(0x09, 't1', 't1', 4))
    code.append(I(0x2b, 't0', 't7', 0x1810)); code.append(I(0x09, 't5', 't5', 0xffff))
    j('gp0'); code.append(nop)
    L('gp1'); code.append(I(0x23, 't1', 't7', 0)); code.append(I(0x09, 't1', 't1', 4))
    code.append(I(0x2b, 't0', 't7', 0x1814)); j('loop'); code.append(nop)
    L('w16'); code.append(I(0x23, 't1', 't6', 0)); code.append(I(0x23, 't1', 't7', 4))
    code.append(I(0x09, 't1', 't1', 8)); code.append(I(0x29, 't6', 't7', 0)); j('loop'); code.append(nop)
    L('w32'); code.append(I(0x23, 't1', 't6', 0)); code.append(I(0x23, 't1', 't7', 4))
    code.append(I(0x09, 't1', 't1', 8)); code.append(I(0x2b, 't6', 't7', 0)); j('loop'); code.append(nop)
    L('wait'); beq('t5', 'zero', 'loop'); code.append(nop)
    L('w1'); code.append(I(0x23, 't0', 't7', 0x1070)); code.append(nop)
    code.append(I(0x0c, 't7', 't7', 1)); beq('t7', 'zero', 'w1'); code.append(nop)
    code.append(I(0x09, 'zero', 't7', 0xfffe)); code.append(I(0x2b, 't0', 't7', 0x1070))  # ack vblank
    code.append(I(0x09, 't5', 't5', 0xffff)); j('wait'); code.append(nop)
    return code, labels, fix


def make_exe(path):
    base = 0x80010000
    code, labels, fix = program(0)
    data_addr = base + len(code) * 4
    code, labels, fix = program(data_addr)
    first = open(SOUND_ADPCM, 'rb').read()
    sample = first + open(CHIME_ADPCM, 'rb').read()
    stream = build(data_addr, sample, len(first))
    for at, kind, lab in fix:
        if kind == 'b': code[at] |= (labels[lab] - at - 1) & 0xffff
        else: code[at] |= ((base + labels[lab] * 4) >> 2) & 0x3ffffff
    body = struct.pack('<%dI' % len(code), *code) + struct.pack('<%dI' % len(stream), *stream) + sample
    body += b'\0' * (-len(body) % 0x800)
    hdr = bytearray(0x800)
    hdr[0:8] = b'PS-X EXE'
    struct.pack_into('<IIII', hdr, 0x10, base, 0, base, len(body))
    struct.pack_into('<II', hdr, 0x30, 0x801FFFF0, 0)
    open(path, 'wb').write(bytes(hdr) + body)
    print(f'{path}: {len(body)} bytes, {len(stream)} stream words')


# ---------------- the same screens, packed for the PSXP BIOS ROM ----------------
# The BIOS draws each frame from these packets: every packet is stored at full
# brightness, with a mask saying which of its words are colours, and the BIOS scales
# those colours by the fade amount (that's what scene(k) does, so it looks the same).

def colour_mask(op):
    """which words of a GPU command are colours (bit n = word n)"""
    if op in (0x38, 0x3A): return 0b1010101       # Gouraud quad
    if op in (0x30, 0x32): return 0b10101         # Gouraud triangle
    if op in (0x02, 0x20, 0x22, 0x28, 0x2A, 0x64, 0x66): return 1
    if op >= 0xE1: return 0
    raise ValueError(hex(op))


def packets(words):
    """split a scene's GPU words into packets: [count | mask << 8, words...]"""
    sizes = {0x02: 3, 0x20: 4, 0x30: 6, 0x38: 8, 0x3A: 8, 0x64: 4}
    out, i = [], 0
    while i < len(words):
        op = words[i] >> 24
        n = 1 if op >= 0xE1 else sizes[op]
        out += [n | (colour_mask(op) << 8)] + words[i:i + n]
        i += n
    return out


def export_rom(path):
    tw, th, _, placed, placed2 = assets()
    # the letters as 1 bit per pixel (the BIOS turns them back into 15-bit white)
    tex = bytearray((tw * th + 7) // 8)
    px = []
    for w in _:
        px += [w & 0xffff, w >> 16]
    for n, p in enumerate(px):
        if p: tex[n >> 3] |= 1 << (n & 7)
    s1 = packets(scene(1.0, placed))
    s2 = packets(scene2(1.0, placed2))
    first = open(SOUND_ADPCM, 'rb').read()
    chime = open(CHIME_ADPCM, 'rb').read()
    sound = first + chime
    sound += bytes(1) * (-len(sound) % 64)          # whole 64-byte DMA blocks
    parts = [struct.pack('<%dI' % len(s1), *s1), struct.pack('<%dI' % len(s2), *s2), bytes(tex), sound]
    hdr_len = 4 + 4 * 12
    offs, at = [], hdr_len
    for p_ in parts:
        offs.append(at)
        at += len(p_) + (-len(p_) % 4)
    hdr = b'PSXB' + struct.pack('<12I', tw, th, TEX_X, TEX_Y,
                                offs[0], len(s1), offs[1], len(s2), offs[2], offs[3], len(sound), len(first))
    blob = bytearray(hdr)
    for p_ in parts:
        blob += p_ + bytes(1) * (-len(p_) % 4)
    open(path, 'wb').write(blob)
    print(f'{path}: {len(blob)} bytes (scene 1 {len(s1)} words, scene 2 {len(s2)} words, '
          f'letters {tw}x{th}, sound {len(sound)} bytes)')


if __name__ == '__main__':
    if sys.argv[1] == '--rom':
        export_rom(sys.argv[2])
    else:
        make_exe(sys.argv[1])
