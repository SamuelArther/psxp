# Extra test programs that aren't part of ps1-tests, scored headless.
#
#   python tests/extra.py [--bios real|builtin|both] [--amidog] [names...]
#
# Peter Lemon's CPU and GTE tests (github.com/PeterLemon/PSX, CPUTest/): each one runs a list
# of instructions with known inputs, compares every answer with the value a real PS1 gives
# (written in the test), and draws a green "PASS" or a red "FAIL" for each row. We read the
# picture back from VRAM: there must be no red text at all, and the green PASS column must be
# there. Get them with:
#     git clone --depth 1 https://github.com/PeterLemon/PSX tests/roms/peterlemon/src
# (tests/roms is not part of the repo.)
#
# amidog's psxtest_cpu / psxtest_cpx (--amidog, about 15 minutes) and psxtest_gte
# (--amidog gte; very slow: about 570,000 frames, nearly 3 hours, because its MVMVA test
# alone takes about 420,000 frames): menus of CPU, COP0 (exceptions, interrupts, breakpoints)
# and GTE tests, each checked against values measured on a real PS1, timing
# included. We press Start ("run all"), let it finish and read the result screen: every
# test has an X/F/V/T line (exception, flags, value, timing) that is green (OK), brown (not
# checked), yellow (warning) or red (error). There must be no yellow or red, and the line at
# the bottom that names the test being run must be gone (= all done). The TTY must not show
# any "exception got/wanted" lines either. Put the three .exe files in
# tests/roms/amidog/{cpu,cpx,gte}/ (from psx.amidog.se).
#
# One emulator at a time (no parallel runs: keeps the fans quiet).
import glob, os, subprocess, sys
from PIL import Image

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, 'target-fin', 'release', 'psxp.exe')
REAL_BIOS = os.path.join(os.path.expanduser('~'), '.psxp', 'bios', 'scph5501.bin')
LEMON = os.path.join(ROOT, 'tests', 'roms', 'peterlemon', 'src', 'CPUTest')

def lemon_tests():
    return sorted(glob.glob(os.path.join(LEMON, '**', '*.exe'), recursive=True))

def score_lemon(ppm):
    """(ok, why) from the screen: count red FAIL pixels and green PASS pixels."""
    # (only the "Test" column on the right, under its heading: the headings themselves are
    # drawn in red too)
    im = Image.open(ppm).convert('RGB').crop((272, 24, 320, 240))
    red = green = 0
    for r, g, b in im.get_flattened_data():
        if r >= 100 and g < 60 and b < 60: red += 1
        if g >= 100 and r < 60 and b < 60: green += 1
    if red: return False, f'FAIL drawn ({red} red pixels)'
    if not green: return False, 'no PASS drawn'
    return True, f'all PASS ({green} green pixels)'

def run(exe_path, bios, n=50_000_000):
    name = os.path.relpath(exe_path, LEMON).replace('\\', '/')
    ppm = os.path.join(ROOT, 'tests', 'out', 'extra-' + os.path.basename(exe_path)[:-4] + ('' if bios == 'real' else '-builtin') + '.ppm')
    args = [EXE, '--bios', REAL_BIOS if bios == 'real' else 'builtin', str(n), exe_path, ppm]
    subprocess.run(args, capture_output=True, env=dict(os.environ, PSXP_HIDDEN='1'), timeout=600, cwd=ROOT)
    if not os.path.exists(ppm): return name, False, 'no VRAM dump'
    return (name, *score_lemon(ppm))

AMIDOG_DIR = os.path.join(ROOT, 'tests', 'roms', 'amidog')
# how many frames each one needs to finish (with some to spare), and when to press Start.
# psxtest_cpu runs everything by itself. The other two wait in a menu: Start (twice, in case
# the first one comes while the program is still setting up the pads) = run all. The menu
# is up by frame 300 with Sony's BIOS and by about 600 with ours, so press after that.
AMIDOG = {'cpu': (4000, None), 'cpx': (24000, '800:start,1000:start'), 'gte': (600000, '800:start,1000:start')}

def run_amidog(name, bios):
    exe = os.path.join(AMIDOG_DIR, name, f'psxtest_{name}.exe')
    if not os.path.exists(exe): return f'amidog/{name}', False, 'not downloaded'
    frames, presses = AMIDOG[name]
    out = os.path.join(ROOT, 'tests', 'out', f'amidog-{name}' + ('' if bios == 'real' else '-builtin'))
    os.makedirs(out, exist_ok=True)
    shot = os.path.join(out, f'frame_{frames:05d}.png')
    if os.path.exists(shot): os.remove(shot)
    args = [EXE, 'play', exe, '--hidden', '--uncapped', '--mute', '--frames', str(frames),
            '--dump', str(frames), '--dump-dir', out, '--bios', REAL_BIOS if bios == 'real' else 'builtin']
    if presses: args += ['--press', presses]
    r = subprocess.run(args, capture_output=True, text=True, errors='replace', env=dict(os.environ, PSXP_HIDDEN='1'), cwd=ROOT)
    log = r.stdout + r.stderr
    with open(out + '.log', 'w', encoding='utf-8') as f: f.write(log)
    bad = [l for l in log.splitlines() if 'exception got' in l]
    if bad: return f'amidog/{name}', False, f'{len(bad)} exceptions differ, first: {bad[0].strip()[:90]}'
    if not os.path.exists(shot): return f'amidog/{name}', False, 'no screenshot'
    im = Image.open(shot).convert('RGB')
    w, h = im.size
    # the bottom line names the test that's running; empty = all done
    running = any(im.getpixel((x, y)) != (0, 0, 0) for y in range(210, 216) for x in range(0, min(w, 300)))
    if running: return f'amidog/{name}', False, 'still running at the end (needs more frames?)'
    red = yellow = green = 0
    for r_, g, b in im.crop((0, 0, w, 200)).get_flattened_data():
        if r_ >= 200 and g < 60 and b < 60: red += 1
        elif r_ >= 200 and g >= 200 and b < 60: yellow += 1
        elif g >= 200 and r_ < 60 and b < 60: green += 1
    if red or yellow: return f'amidog/{name}', False, f'errors on screen ({red} red, {yellow} yellow pixels), see {shot}'
    if not green: return f'amidog/{name}', False, 'no results on screen'
    return f'amidog/{name}', True, 'all OK'

def main():
    args = sys.argv[1:]
    bioses, names, amidog = ['real', 'builtin'], [], False
    while args:
        a = args.pop(0)
        if a == '--bios': b = args.pop(0); bioses = ['real', 'builtin'] if b == 'both' else [b]
        elif a == '--amidog': amidog = True
        else: names.append(a)
    tests = [t for t in lemon_tests() if not names or any(n.lower() in t.lower() for n in names)]
    if not tests and not amidog: print('no tests found (see the top of this file for where to get them)'); sys.exit(1)
    ok_all = True
    for bios in bioses:
        if tests:
            res = [run(t, bios) for t in tests]
            passed = sum(ok for _, ok, _ in res)
            ok_all &= passed == len(res)
            print(f'--- Peter Lemon CPU/GTE tests, {bios} BIOS: {passed}/{len(res)} pass', flush=True)
            for name, ok, why in res: print(f'  {"PASS" if ok else "FAIL"}  {name:40s} {why}', flush=True)
        if amidog:
            # psxtest_gte only when asked for by name ("--amidog gte"): it runs for hours
            res = [run_amidog(n, bios) for n in ('cpu', 'cpx', 'gte') if (n in names) or (not names and n != 'gte')]
            passed = sum(ok for _, ok, _ in res)
            ok_all &= passed == len(res)
            print(f'--- amidog psxtest, {bios} BIOS: {passed}/{len(res)} pass', flush=True)
            for name, ok, why in res: print(f'  {"PASS" if ok else "FAIL"}  {name:40s} {why}', flush=True)
    sys.exit(0 if ok_all else 1)

if __name__ == '__main__':
    main()
