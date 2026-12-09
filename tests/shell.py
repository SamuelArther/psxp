# Sony BIOS screen regression test: the Sony logo and the menu must look solid on EVERY frame.
#
#   python tests/shell.py [--exe path/to/psxp.exe]
#
# Both screens run in 480-line interlaced mode: the TV shows the odd lines, then the even
# lines, and the console draws the next picture into whichever half isn't on screen right
# now (see `skip_lines` in src/gpu.rs). Two things went wrong before:
#   - the menu's white "MEMORY CARD" / "MAIN MENU" text was missing from almost every frame
#     (it only flashed up for 4 frames out of every 67);
#   - the Sony logo's diamond was only there every other frame, and later the logo looked
#     washed out every other frame with stripes across the background.
#
# This boots Sony's BIOS with no disc (headless: no window, no sound) and saves frames.
#   - Logo (frames 330-420): every frame must have the colored diamond, and two frames in a
#     row must look almost the same (no flicker), with no stripes (every line looks like
#     the line under it, in the plain background at the top of the screen).
#   - Menu (frames 800-1000, it has settled by then): every frame must have the white text.
# "psxp play" with no game never touches the CD drive.
import glob, os, shutil, subprocess, sys, tempfile
from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, 'target-fin', 'release', 'psxp.exe')
REAL_BIOS = os.path.join(os.path.expanduser('~'), '.psxp', 'bios', 'scph5501.bin')
FIRST, LAST = 800, 1000
LOGO_FIRST, LOGO_LAST = 330, 420
# the diamond has about 33,000 colored pixels at 640x480 (none before it shows up)
LOGO_NEED = 20000
# where the text is, in a 640x480 picture: "MEMORY CARD" and the "MAIN MENU" box
AREAS = {'MEMORY CARD': (25, 210, 300, 250), 'MAIN MENU': (455, 45, 620, 85)}
# white pixels each area has when the text is there (about 3900 and 1400; none without it)
NEED = 1000

def white(im, box):
    sx, sy = im.size[0] / 640, im.size[1] / 480
    x0, y0, x1, y1 = box
    crop = im.crop((int(x0 * sx), int(y0 * sy), int(x1 * sx), int(y1 * sy)))
    return sum(1 for p in crop.get_flattened_data() if min(p) >= 230)

def colored(im):
    return sum(1 for p in im.resize((640, 480)).get_flattened_data() if max(p) - min(p) > 40)

def stripes(im):
    """How different each line is from the line under it, in the plain background at the
    top of the screen (0 when there are no stripes)."""
    im = im.resize((640, 480), Image.NEAREST).convert('L')
    px = im.load()
    return max(abs(px[x, y] - px[x, y + 1]) for x in range(0, 640, 8) for y in range(4, 40))

def check_logo(out):
    problems = []
    counts = {}
    for f in range(LOGO_FIRST, LOGO_LAST + 1):
        im = Image.open(os.path.join(out, f'frame_{f:05d}.png')).convert('RGB')
        n = counts[f] = colored(im)
        if n < LOGO_NEED: problems.append(f'frame {f}: no diamond ({n} colored pixels)')
        st = stripes(im)
        if st > 16: problems.append(f'frame {f}: stripes (lines differ by {st})')
    # flicker: a frame that's very different from BOTH of its neighbors, in the same way
    # (the logo zooms and fades in smoothly, and "SONY" appearing is a single step)
    for f in range(LOGO_FIRST + 1, LOGO_LAST):
        a, b, c = counts[f - 1], counts[f], counts[f + 1]
        if (b - a) * (b - c) > 0 and min(abs(b - a), abs(b - c)) > b // 10:
            problems.append(f'frame {f}: flicker ({a} -> {b} -> {c} colored pixels)')
    return problems

def main():
    global EXE
    if sys.argv[1:2] == ["--exe"]: EXE = os.path.abspath(sys.argv[2])
    if not os.path.exists(REAL_BIOS): print(f'no BIOS at {REAL_BIOS}'); sys.exit(1)
    out = tempfile.mkdtemp(prefix='psxp-shell-')
    try:
        frames = ','.join(str(f) for f in [*range(LOGO_FIRST, LOGO_LAST + 1), *range(FIRST, LAST + 1)])
        subprocess.run([EXE, 'play', '--hidden', '--uncapped', '--mute', '--bios', REAL_BIOS,
                        '--frames', str(LAST), '--dump', frames, '--dump-dir', out],
                       capture_output=True, env=dict(os.environ, PSXP_HIDDEN='1'), cwd=ROOT, timeout=600)
        want = (LOGO_LAST - LOGO_FIRST + 1) + (LAST - FIRST + 1)
        if len(glob.glob(os.path.join(out, 'frame_*.png'))) != want:
            print(f'FAIL  got {len(glob.glob(os.path.join(out, "frame_*.png")))} frames, wanted {want}'); sys.exit(1)
        bad = check_logo(out)
        if bad:
            print(f'FAIL  Sony logo: {len(bad)} problems, first: {bad[0]}'); sys.exit(1)
        print(f'PASS  Sony logo solid on all {LOGO_LAST - LOGO_FIRST + 1} frames ({LOGO_FIRST}-{LOGO_LAST})')
        shots = [os.path.join(out, f'frame_{f:05d}.png') for f in range(FIRST, LAST + 1)]
        missing = []
        for s in shots:
            im = Image.open(s).convert('RGB')
            gone = [name for name, box in AREAS.items() if white(im, box) < NEED]
            if gone: missing.append((os.path.basename(s), gone))
        if missing:
            print(f'FAIL  text missing on {len(missing)} of {len(shots)} frames, first: {missing[0][0]} ({", ".join(missing[0][1])})')
            sys.exit(1)
        print(f'PASS  BIOS menu text on all {len(shots)} frames ({FIRST}-{LAST})')
    finally:
        shutil.rmtree(out, ignore_errors=True)

if __name__ == '__main__':
    main()
