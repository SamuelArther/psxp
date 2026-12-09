# Sony BIOS menu regression test: the menu's text must be on screen on EVERY frame.
#
#   python tests/shell.py [--exe path/to/psxp.exe]
#
# What went wrong before (see `shown` in src/gpu.rs): the menu runs in 480-line interlaced
# mode and draws its white "MEMORY CARD" / "CD PLAYER" / "MAIN MENU" text during vblank,
# after everything else. We used to show each picture at the START of vblank, so the text
# was missing from almost every frame (it only flashed up for 4 frames out of every 67, when
# the menu skipped a redraw). On a real PS1 the text is there all the time.
#
# This boots Sony's BIOS with no disc (headless: no window, no sound), saves frames
# 800-1000 (the menu has settled by then) and checks that every one of them has the white
# text in both places. "psxp play" with no game never touches the CD drive.
import glob, os, shutil, subprocess, sys, tempfile
from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, 'target-fin', 'release', 'psxp.exe')
REAL_BIOS = os.path.join(os.path.expanduser('~'), '.psxp', 'bios', 'scph5501.bin')
FIRST, LAST = 800, 1000
# where the text is, in a 640x480 picture: "MEMORY CARD" and the "MAIN MENU" box
AREAS = {'MEMORY CARD': (25, 210, 300, 250), 'MAIN MENU': (455, 45, 620, 85)}
# white pixels each area has when the text is there (about 3900 and 1400; none without it)
NEED = 1000

def white(im, box):
    sx, sy = im.size[0] / 640, im.size[1] / 480
    x0, y0, x1, y1 = box
    crop = im.crop((int(x0 * sx), int(y0 * sy), int(x1 * sx), int(y1 * sy)))
    return sum(1 for p in crop.get_flattened_data() if min(p) >= 230)

def main():
    global EXE
    if sys.argv[1:2] == ["--exe"]: EXE = os.path.abspath(sys.argv[2])
    if not os.path.exists(REAL_BIOS): print(f'no BIOS at {REAL_BIOS}'); sys.exit(1)
    out = tempfile.mkdtemp(prefix='psxp-shell-')
    try:
        frames = ','.join(str(f) for f in range(FIRST, LAST + 1))
        subprocess.run([EXE, 'play', '--hidden', '--uncapped', '--mute', '--bios', REAL_BIOS,
                        '--frames', str(LAST), '--dump', frames, '--dump-dir', out],
                       capture_output=True, env=dict(os.environ, PSXP_HIDDEN='1'), cwd=ROOT, timeout=600)
        shots = sorted(glob.glob(os.path.join(out, 'frame_*.png')))
        if len(shots) != LAST - FIRST + 1:
            print(f'FAIL  got {len(shots)} frames, wanted {LAST - FIRST + 1}'); sys.exit(1)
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
