# Compare PSXP's VRAM after a GPU test with the real-PS1 capture that ships with the test.
import sys
from PIL import Image, ImageChops
t = sys.argv[1]
a = Image.open(f'tests/out/{t}.ppm').convert('RGB')
b = Image.open(f'tests/roms/gpu/{t}/vram.png').convert('RGB')
if a.size != b.size: print(t, 'size', a.size, b.size); b = b.resize(a.size)
d = ImageChops.difference(a, b).convert('L').point(lambda v: 255 if v > 8 else 0)
# VRAM the test never touches holds whatever the real console had in it (it isn't cleared at power-on),
# so ignore spots where we have nothing drawn and the capture has that leftover
pa, pb, pd = a.load(), b.load(), d.load()
for y in range(a.size[1]):
    for x in range(a.size[0]):
        if pd[x, y] and pa[x, y] == (0, 0, 0) and pb[x, y] == (248, 248, 248): pd[x, y] = 0
n = sum(1 for v in d.get_flattened_data() if v)
d.save(f'tests/out/{t}-diff.png')
print(f'{t:22s} {"PASS" if n == 0 else "diff pixels: " + str(n)}')
