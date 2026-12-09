# GTA 1 regression test: the intro movies must be on screen, not a black screen.
#
#   python tests/gta1.py [--exe path/to/psxp.exe]
#
# What went wrong before: the picture went black at about frame 1300 while the sound kept
# playing. GTA's movie player switches the DMA interrupts with byte-sized loads and stores
# to the middle of the DICR register (1F8010F6h). We ignored where in the register those
# bytes went, and we also set and kept DMA "done" flags the real console doesn't (psx-spx,
# DICR). An old CD-ROM "done" flag then looked like the first movie sector had arrived,
# the player's ring buffer got out of step, and it never showed a frame.
#
# This boots the game with each BIOS (headless: no window, no sound) and saves frames
# 1600-2400: the Take 2 logo movie and the start of the next one. Every frame must have a
# picture (not black), and the picture must keep changing (a movie, not a still).
#
# The game is never part of the repo:
#   PSXP_GTA1  the disc image (default: ~/Games/PS1/Grand Theft Auto (USA).chd)
# If it isn't there, the test says SKIP and passes.
import glob, os, shutil, subprocess, sys, tempfile
from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, 'target-fin', 'release', 'psxp.exe')
GAME = os.environ.get('PSXP_GTA1', os.path.join(os.path.expanduser('~'), 'Games', 'PS1', 'Grand Theft Auto (USA).chd'))
REAL_BIOS = os.path.join(os.path.expanduser('~'), '.psxp', 'bios', 'scph5501.bin')
FRAMES = list(range(1600, 2401, 50))

def lit(im):
    """How many pixels aren't (nearly) black."""
    return sum(1 for p in im.resize((160, 120)).get_flattened_data() if max(p) > 24)

def check(bios):
    out = tempfile.mkdtemp(prefix='psxp-gta1-')
    try:
        cmd = [EXE, 'play', GAME, '--hidden', '--uncapped', '--mute', '--frames', str(FRAMES[-1]),
               '--dump', ','.join(map(str, FRAMES)), '--dump-dir', out]
        if bios: cmd += ['--bios', bios]
        subprocess.run(cmd, capture_output=True, env=dict(os.environ, PSXP_HIDDEN='1'), cwd=ROOT, timeout=900)
        name = 'Sony BIOS' if bios else 'built-in BIOS'
        shots = sorted(glob.glob(os.path.join(out, 'frame_*.png')))
        if len(shots) != len(FRAMES):
            return f'{name}: got {len(shots)} frames, wanted {len(FRAMES)}'
        seen = set()
        for s in shots:
            im = Image.open(s).convert('RGB')
            if lit(im) < 160 * 120 // 50:
                return f'{name}: {os.path.basename(s)} is black'
            seen.add(im.tobytes())
        if len(seen) < len(FRAMES) // 2:
            return f'{name}: only {len(seen)} different pictures in {len(FRAMES)} frames (movie stuck?)'
        print(f'PASS  {name}: a moving picture on all {len(FRAMES)} frames checked ({FRAMES[0]}-{FRAMES[-1]})')
        return None
    finally:
        shutil.rmtree(out, ignore_errors=True)

def main():
    global EXE
    if sys.argv[1:2] == ['--exe']: EXE = os.path.abspath(sys.argv[2])
    if not os.path.exists(GAME):
        print(f'SKIP  no GTA 1 disc image at {GAME} (set PSXP_GTA1)'); return
    bad = [e for e in (check(None), check(REAL_BIOS) if os.path.exists(REAL_BIOS) else None) if e]
    for e in bad: print(f'FAIL  {e}')
    if bad: sys.exit(1)

if __name__ == '__main__':
    main()
