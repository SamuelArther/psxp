# Compare PSXP's VRAM after an MDEC test with the real-PS1 capture that ships with the test.
#   python tests/mdeccmp.py <our dump name in tests/out, without .ppm> <reference png under tests/roms/mdec>
#   e.g. python tests/mdeccmp.py mdec-frame15bit-dma frame/vram-15bit.png
#
# Both pictures are VRAM shown as 15-bit color, each 5-bit channel scaled up by x<<3
# (0..31 -> 0..248). 24-bit tests are captured the same way: VRAM just holds the raw
# bytes (R,G,B,R,G,B...) and the capture shows each 16-bit halfword as if it were a
# 15-bit pixel. So comparing the 5-bit channels compares every bit of the picture except
# bit 15 of each halfword (the capture can't show that bit).
# Mono tests (4bit/8bit) are grey ("L") images: the same value in all three channels.
# In 24-bit tests, a byte that's off by 1 can show up as up to 31 in one 5-bit channel
# (the bytes are split across channels), so "biggest difference: 31" there is still tiny.
#
# How each test has to be run (instruction counts for psxp.exe), and why:
#   8bit, 4bit            30M. These tests also print a memory dump; compare it with the
#                         dump in their psx.log. (Their psx.log came from a slightly
#                         different build: it says blockSize=0x8, ours is hard-wired to
#                         0x20, and data sits at other addresses. The data is identical.)
#   frame-*-dma           60M.
#   movie-15bit/24bit     Stop at a strip read, not an instruction count:
#                         PSXP_STOP_TEXT='readDecodedDma(' PSXP_STOP_COUNT=1038 (15-bit) or
#                         1006 (24-bit), and any big count like 200000000. The movie
#                         references are a photo of the screen taken in the MIDDLE of the
#                         movie (once the 65th / 63rd frame is all in VRAM); see the note in
#                         tests/ps1tests.py for how those two numbers were found.
#   frame-15bit / frame-24bit (no DMA): NOT comparable with the shared reference.
#       - frame-15bit's read loop (0x800109e0) waits for "output FIFO not empty" after EVERY
#         word, including the very last one. The real-hardware step-by-step log shows the
#         status is 0x8604ffff (empty) after the last word, so on a real PS1 it waits forever
#         too, and the last 16-pixel column (x=304..319) never reaches VRAM. Everything
#         else matches the DMA version exactly (the only extra diffs are that column).
#         The shared frame/vram-15bit.png must have been captured with the DMA build.
#       - frame-24bit prints "Swizzling for colorDepth 24 not implemented": the test
#         itself doesn't put 24-bit blocks in the right places, so its picture is scrambled.
import sys
from PIL import Image

ours, ref = sys.argv[1], sys.argv[2]
a = Image.open(f'tests/out/{ours}.ppm').convert('RGB')
b = Image.open(f'tests/roms/mdec/{ref}').convert('RGB')
assert a.size == b.size, (a.size, b.size)
pa, pb = a.load(), b.load()
w, h = a.size
diff = Image.new('L', a.size)
pd = diff.load()
n = 0
worst = 0
for y in range(h):
    for x in range(w):
        ca, cb = pa[x, y], pb[x, y]
        if ca != cb:
            n += 1
            pd[x, y] = 255
            worst = max(worst, max(abs(i - j) >> 3 for i, j in zip(ca, cb)))
diff.save(f'tests/out/{ours}-diff.png')
print(f'{ours:24s} {"PASS" if n == 0 else f"diff pixels: {n} (biggest channel difference: {worst} in 5-bit units)"}')
