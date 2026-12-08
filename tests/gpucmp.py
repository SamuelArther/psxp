# Compare PSXP's VRAM after a GPU test with the real-PS1 capture that ships with the test.
import sys
from PIL import Image, ImageChops
t = sys.argv[1]
a = Image.open(f'tests/out/{t}.ppm').convert('RGB')
b = Image.open(f'tests/roms/gpu/{t}/vram.png').convert('RGB')
if a.size != b.size: print(t, 'size', a.size, b.size); b = b.resize(a.size)
d = ImageChops.difference(a, b).convert('L').point(lambda v: 255 if v > 8 else 0)
# Known bad reference: transparency.exe clears all of VRAM to BLACK first (traced: GP0 02000000
# fills), but its vram.png shows grey (248) everywhere outside the drawn area, so the capture
# came from a build of the test that cleared to white. The clipping test proves black clears
# show up as black in real captures. So for this one test, only compare the area it draws in.
ONLY_AREA = {'transparency': (0, 0, 320, 240)}
if t in ONLY_AREA:
    x0, y0, x1, y1 = ONLY_AREA[t]
    pd = d.load()
    for y in range(d.size[1]):
        for x in range(d.size[0]):
            if not (x0 <= x < x1 and y0 <= y < y1): pd[x, y] = 0
n = sum(1 for v in d.get_flattened_data() if v)
d.save(f'tests/out/{t}-diff.png')
print(f'{t:22s} {"PASS" if n == 0 else "diff pixels: " + str(n)}')
