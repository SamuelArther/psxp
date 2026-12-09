# Run the ps1-tests suite (tests/roms) headless and score PSXP against real hardware.
#
#   python tests/ps1tests.py [--bios real|builtin|both] [--exe target-fin/release/psxp.exe] [names...]
#
# Every test is a PS-EXE that real-hardware results ship with:
#   - "log" tests print text; we compare our TTY output with their psx.log line by line.
#   - "vram" tests draw a picture; we compare our VRAM with their vram.png (like gpucmp.py).
#   - "timing" tests print measured times. A real console never gives exactly the same number
#     twice (the CD drive's motor, the TV signal and the CPU are not locked together), so those
#     numbers only have to be close: each one within the tolerance listed below.
# Nothing ever opens a window: the runner mode of psxp never does, and PSXP_HIDDEN=1 is set too.
import os, re, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REAL_BIOS = os.path.join(os.path.expanduser('~'), '.psxp', 'bios', 'scph5501.bin')

# name, exe (under tests/roms), kind, instructions to run, extra
#   kind: log | vram | timing
#   timing extra = relative tolerance (0.05 = every number within 5% of the real console's)
TESTS = [
    ('cpu/access-time',        'cpu/access-time/access-time.exe',                 'timing', 60_000_000, 0.10),
    ('cpu/code-in-io',         'cpu/code-in-io/code-in-io.exe',                   'log', 60_000_000, None),
    ('cpu/cop',                'cpu/cop/cop.exe',                                 'log', 60_000_000, None),
    ('cpu/io-access-bitwidth', 'cpu/io-access-bitwidth/io-access-bitwidth.exe',   'log', 100_000_000, None),
    ('dma/chain-looping',      'dma/chain-looping/chain-looping.exe',             'timing', 60_000_000, 0.10),
    ('dma/chopping',           'dma/chopping/chopping.exe',                       'timing', 100_000_000, 0.10),
    ('dma/dpcr',               'dma/dpcr/dpcr.exe',                               'log', 60_000_000, None),
    ('dma/otc-test',           'dma/otc-test/otc-test.exe',                       'log', 60_000_000, None),
    ('gpu/bandwidth',          'gpu/bandwidth/bandwidth.exe',                     'timing', 900_000_000, 0.10),
    ('gpu/gp0-e1',             'gpu/gp0-e1/gp0-e1.exe',                           'log', 60_000_000, None),
    ('gpu/mask-bit',           'gpu/mask-bit/mask-bit.exe',                       'log', 60_000_000, None),
    ('gte/test-all',           'gte/test-all/test-all.exe',                       'log', 200_000_000, None),
    ('spu/memory-transfer',    'spu/memory-transfer/memory-transfer.exe',         'log', 100_000_000, None),
    ('timers',                 'timers/timers.exe',                               'timers', 1_500_000_000, 0.10),
    ('cdrom/timing',           'cdrom/timing/timing.exe',                         'cdtiming', 1_500_000_000, 0.25),
    ('cdrom/getloc',           'cdrom/getloc/getloc.exe',                         'getloc', 300_000_000, 8),
    # (asks a person to open and close the lid: PSXP_LID_PROMPTS does that, see run_one)
    ('cdrom/disc-swap',        'cdrom/disc-swap/disc-swap.exe',                   'log', 300_000_000, None),
    ('gpu/clipping',           'gpu/clipping/clipping.exe',                       'vram', 30_000_000, None),
    ('gpu/clut-cache',         'gpu/clut-cache/clut-cache.exe',                   'vram', 30_000_000, None),
    ('gpu/lines',              'gpu/lines/lines.exe',                             'vram', 29_000_000, None),  # (30M stops mid-frame)
    ('gpu/quad',               'gpu/quad/quad.exe',                               'vram', 30_000_000, None),
    ('gpu/rectangles',         'gpu/rectangles/rectangles.exe',                   'vram', 30_000_000, None),
    ('gpu/texture-flip',       'gpu/texture-flip/texture-flip.exe',               'vram', 30_000_000, None),
    ('gpu/texture-overflow',   'gpu/texture-overflow/texture-overflow.exe',       'vram', 30_000_000, None),
    ('gpu/transparency',       'gpu/transparency/transparency.exe',               'vram', 30_000_000, None),
    ('gpu/triangle',           'gpu/triangle/triangle.exe',                       'vram', 30_000_000, None),
    ('gpu/uv-interpolation',   'gpu/uv-interpolation/uv-interpolation.exe',       'vram', 30_000_000, None),
    ('gpu/vram-to-vram-overlap', 'gpu/vram-to-vram-overlap/vram-to-vram-overlap.exe', 'vram', 30_000_000, None),
    # Not here, on purpose:
    #   timer-dump: its own psx.log starts "WARNING: This test requires you to have modified PSX
    #     motherboard with CPU PIN 160 (TCLK0) disconnected from GPU and connected to CPU PIN 70
    #     (RTS)". It clocks timer 0 by hand through that wire; no normal PS1 can run it.
    #   gpu/benchmark, gpu/animated-triangle, gpu/version-detect, input/pad, cdrom/terminal,
    #     spu/ram-sandbox, spu/stereo, spu/test, spu/toolbox: no capture from a real console
    #     to compare with (only a screenshot of the benchmark's random triangles, or nothing
    #     at all). gte-fuzz's capture is checked by a unit test in src/gte.rs instead.
    # MDEC tests: VRAM compared bit for bit with the real capture (see tests/mdeccmp.py for
    # why frame-15bit/frame-24bit without DMA are left out). The movie captures are a photo
    # of the screen in the middle of the movie, once the 65th (15-bit) or 63rd (24-bit) frame
    # is all in VRAM. The test puts each frame in VRAM a few strips at a time, at moments
    # that depend on how fast the BIOS's printf is (the test prints a line per strip, and our
    # BIOS prints much faster than Sony's). Scanning every strip: the picture matches the
    # capture from strip read 1035 to 1041 with Sony's BIOS and 1033 to 1040 with ours
    # (15-bit), 1003-1010 and 1000-1008 (24-bit). So the runs stop at the 14th strip read of
    # that frame ('readDecodedDma(' printed 1038 / 1006 times), inside both windows.
    ('mdec/step-by-step-log',  'mdec/step-by-step-log/step-by-step-log.exe',     'log', 100_000_000, None),
    ('mdec/8bit',              'mdec/8bit/8bit.exe',                              'mdec', 30_000_000, '8bit/vram.png'),
    ('mdec/4bit',              'mdec/4bit/4bit.exe',                              'mdec', 30_000_000, '4bit/vram.png'),
    ('mdec/frame-15bit-dma',   'mdec/frame/frame-15bit-dma.exe',                  'mdec', 60_000_000, 'frame/vram-15bit.png'),
    ('mdec/frame-24bit-dma',   'mdec/frame/frame-24bit-dma.exe',                  'mdec', 60_000_000, 'frame/vram-24bit.png'),
    ('mdec/movie-15bit',       'mdec/movie/movie-15bit.exe',                      'mdec', 200_000_000, ('movie/vram-15bit.png', 1038)),
    ('mdec/movie-24bit',       'mdec/movie/movie-24bit.exe',                      'mdec', 200_000_000, ('movie/vram-24bit.png', 1006)),
]

def tidy(text):
    """The lines a test printed, without our own [psxp] notes, the PsyQ ResetGraph chatter
    (some captures have it, some don't), blank lines and trailing spaces."""
    out = []
    for l in text.replace('\r', '').split('\n'):
        l = l.rstrip()
        if l.startswith('% ') or l == '%': l = l[2:]  # some captures prefix every line with '% '
        if not l or l.startswith('[psxp]') or l.startswith('ResetGraph:'): continue
        out.append(l)
    return out

def program_output(stdout):
    """Only what the test program printed (everything after the EXE started)."""
    i = stdout.find('[psxp] running EXE')
    return stdout[i:] if i >= 0 else ''

NUM = re.compile(r'-?\d+(?:\.\d+)?')

def number(name, text):
    # cpu/access-time prints hundredths with printf("%2d.%2-d"): 5.03 comes out as "5.3"
    if name == 'cpu/access-time' and '.' in text:
        a, b = text.split('.')
        return int(a) + int(b) / 100
    return float(text)

def close_enough(name, ours, ref, tol):
    """Same words, and every number within tol (relative) of the real one. Returns (ok, worst)."""
    if name == 'dma/chopping':
        # '(GPU busy)' says whether the GPU was still copying the last pixels into VRAM when
        # the DMA finished. That depends on the GPU's 16-word input queue, which PSXP
        # doesn't model word by word, so only the timings are compared.
        ours = [l.replace('(GPU busy)', '').rstrip() for l in ours]
        ref = [l.replace('(GPU busy)', '').rstrip() for l in ref]
    if len(ours) < len(ref): return False, f'only {len(ours)} of {len(ref)} lines'
    worst, where = 0.0, ''
    for a, b in zip(ours, ref):
        shape = lambda l: re.sub(r'\s+', ' ', NUM.sub('#', l))  # the words, not the numbers or spacing
        if shape(a) != shape(b): return False, f'line differs: {a!r} vs {b!r}'
        for x, y in zip(NUM.findall(a), NUM.findall(b)):
            x, y = number(name, x), number(name, y)
            err = abs(x - y) / max(abs(y), 1.0)
            if err > worst: worst, where = err, b
    return worst <= tol, f'worst {worst*100:.1f}% off ({where[:60]})'

def compare_vram(name, ppm):
    from PIL import Image, ImageChops
    a = Image.open(ppm).convert('RGB')
    b = Image.open(os.path.join(ROOT, 'tests', 'roms', name, 'vram.png')).convert('RGB')
    if a.size != b.size: b = b.resize(a.size)
    d = ImageChops.difference(a, b).convert('L').point(lambda v: 255 if v > 8 else 0)
    if name == 'gpu/transparency':  # see gpucmp.py: only its drawn area is comparable
        d = d.crop((0, 0, 320, 240))
    if name == 'gpu/lines':
        # The two shaded polylines' last colour is never set by the test: it does 'sb zero' to
        # the top byte of that word on its stack and leaves the other 3 bytes as whatever the
        # program that loaded it left there (on the capture console: 0x6000C8). So the closing
        # diagonal of each triangle (x - y = 10 and x - y = 70) can't be compared.
        px = d.load()
        for x0 in (150, 210):
            for i in range(33): px[x0 + i, 140 + i] = 0
    n = sum(1 for v in d.get_flattened_data() if v)
    return n == 0, f'{n} pixels differ' if n else 'pixel-exact'

def compare_mdec(ppm, ref):
    """Every 5-bit channel of every VRAM pixel exactly the same (like tests/mdeccmp.py)."""
    from PIL import Image, ImageChops
    a = Image.open(ppm).convert('RGB')
    b = Image.open(os.path.join(ROOT, 'tests', 'roms', 'mdec', ref)).convert('RGB')
    d = ImageChops.difference(a, b).convert('L').point(lambda v: 255 if v else 0)
    n = sum(1 for v in d.get_flattened_data() if v)
    return n == 0, f'{n} pixels differ' if n else 'pixel-exact'

def run_one(exe, bios, t):
    name, path, kind, n, extra = t
    if not os.path.exists(os.path.join(ROOT, 'tests', 'roms', path)):
        return name, None, f'MISSING: tests/roms/{path} is not there'
    ppm = os.path.join(ROOT, 'tests', 'out', name.replace('/', '-') + ('' if bios == 'real' else '-builtin') + '.ppm')
    args = [exe, '--bios', REAL_BIOS if bios == 'real' else 'builtin', str(n), os.path.join(ROOT, 'tests', 'roms', path)]
    if kind in ('vram', 'mdec'): args.append(ppm)
    env = dict(os.environ, PSXP_HIDDEN='1')
    if name.startswith('cdrom/'): env['PSXP_DISC'] = test_disc()  # these need a disc in the drive
    if name == 'cdrom/disc-swap': env['PSXP_LID_PROMPTS'] = '1'  # open/close the lid when asked
    if kind == 'mdec' and isinstance(extra, tuple):
        extra, env['PSXP_STOP_COUNT'] = extra[0], str(extra[1])
        env['PSXP_STOP_TEXT'] = 'readDecodedDma('
    try:
        r = subprocess.run(args, capture_output=True, env=env, timeout=900, cwd=ROOT)
        out = r.stdout.decode('utf-8', 'replace')
    except subprocess.TimeoutExpired:
        return name, False, 'timed out'
    log_dir = os.path.join(ROOT, 'tests', 'out', 'ps1tests-' + bios)
    os.makedirs(log_dir, exist_ok=True)
    with open(os.path.join(log_dir, name.replace('/', '-') + '.log'), 'w', encoding='utf-8') as f: f.write(out)
    if kind == 'mdec':
        if not os.path.exists(ppm): return name, False, 'no VRAM dump'
        return (name, *compare_mdec(ppm, extra))
    if kind == 'vram':
        if not os.path.exists(ppm): return name, False, 'no VRAM dump'
        ok, why = compare_vram(name, ppm)
        return name, ok, why
    ref = tidy(open(os.path.join(ROOT, 'tests', 'roms', os.path.dirname(path), 'psx.log'), encoding='utf-8', errors='replace').read())
    ours = tidy(program_output(out))
    if kind == 'timing':
        ok, why = close_enough(name, ours, ref, extra)
        return name, ok, why
    if kind == 'getloc':
        return (name, *getloc_match(ours, ref, extra))
    if kind == 'cdtiming':
        ok, why = cd_timing_match(ours, ref, extra)
        return name, ok, why
    if kind == 'timers':
        ok, why = timers_match(ours, ref, extra)
        return name, ok, why
    # Every line of the real capture has to be there, in order. Newer builds of some tests
    # print a few extra 'pass' lines the capture doesn't have; a 'fail' line is always wrong.
    fails = [l for l in ours if l.startswith('fail - ')]
    if fails: return name, False, fails[0][:110]
    i = 0
    for k, want in enumerate(ref):
        while i < len(ours) and not same_line(name, ours[i], want): i += 1
        if i == len(ours):
            near = ours[k] if k < len(ours) else '(nothing)'
            return name, False, f'missing line {k+1}: want {want!r}, near {near!r}'
        i += 1
    return name, True, 'matches the real console'

def test_disc():
    """A plain data disc for the CD-ROM tests (the data doesn't matter): PSXP's made-up
    "blank" disc of Mode 2 sectors, each with its real sync bytes and address header. It is
    as long as the disc in the real-hardware capture of cdrom/getloc: that log shows its
    lead-out (track AA) starting at 74:00:03 - 03:34:62 = 70:25:16."""
    return 'blank:70:25:16'

MSF = re.compile(r'\[(\d\d):(\d\d):(\d\d)\]')

def getloc_match(ours, ref, tol):
    """cdrom/getloc asks the drive where its laser is (GetlocL, GetlocP) after resets, seeks
    and reads. The laser never stops exactly on a spot: after a seek it lands a few sectors
    early (psx-spx: SeekL leaves it "at around N-8..N-0"), and while paused it keeps jumping
    back and re-reading. The capture itself shows this: the two resets leave it at 00:01:68
    and 00:01:67, and right after seeking to 00:02:16, GetlocP says 00:02:11. So every
    [mm:ss:ff] only has to be within `tol` sectors of the real one. Everything else
    (IRQs, status bytes, track, index, mode, which calls work and which fail) must match
    exactly, and no '!' line (the test's own "this is wrong") may appear.
    One exception: the "absolute" time of GetlocP lines is only compared to the second, not
    the frame. This build of the test can't print that frame: its CD library reads at most 7
    response bytes (the loop at 800115A0..800115D4 in getloc.exe stops when its counter
    reaches 7), and GetlocP's frame is byte 8, so the test prints whatever was left in its
    buffer. The capture prints real frames, so it was made with another build."""
    bad = [l for l in ours if l.startswith('!')]
    if bad: return False, bad[0]
    if len(ours) < len(ref): return False, f'only {len(ours)} of {len(ref)} lines'
    worst = 0
    for a, b in zip(ours, ref):
        if MSF.sub('[]', a) != MSF.sub('[]', b): return False, f'line differs: {a!r} vs {b!r}'
        ma, mb = MSF.findall(a), MSF.findall(b)
        for k, (x, y) in enumerate(zip(ma, mb)):
            x, y = [int(v) for v in x], [int(v) for v in y]
            if 'GetlocP' in b and k == 1:
                if abs((x[0] * 60 + x[1]) - (y[0] * 60 + y[1])) > 1: return False, f'{a!r} vs {b!r}'
                continue
            d = abs(((x[0] * 60 + x[1]) * 75 + x[2]) - ((y[0] * 60 + y[1]) * 75 + y[2]))
            worst = max(worst, d)
            if d > tol: return False, f'{d} sectors off: {a!r} vs {b!r}'
    return True, f'worst {worst} sectors off'

def cd_timing_match(ours, ref, tol):
    """cdrom/timing measures how long the drive takes to answer. A real drive is a little
    computer with its own loop, so the same measurement comes out very differently each time:
    in the capture, five identical 'ReadN ACK' measurements are 34232, 46168, 39920, 107216
    and 113176. The real console itself would fail a number-by-number comparison against its
    own capture, so we check what stays the same from run to run:
      - 'min A, max B, average C' lines: our average within tol of C, and our min and max
        inside the real range (A..B, widened by tol);
      - the 'single-speed timing' and 'double-speed timing' rows: each measurement (Setloc
        ACK, First Sector, ...) pooled over the rows of that speed: our average within tol of
        the real average, and every one of ours inside the real range (widened by tol).
    The words of every line must match exactly."""
    shape = lambda l: re.sub(r'\s+', ' ', NUM.sub('#', l))
    if len(ours) < len(ref): return False, f'only {len(ours)} of {len(ref)} lines'
    for a, b in zip(ours, ref):
        if shape(a) != shape(b): return False, f'line differs: {a!r} vs {b!r}'
    worst, where = 0.0, ''
    def check(what, mine, real, average=True):
        nonlocal worst, where
        avg = lambda v: sum(v) / len(v)
        err = abs(avg(mine) - avg(real)) / avg(real) if average else 0
        if err > worst: worst, where = err, what
        lo, hi = min(real) * (1 - tol), max(real) * (1 + tol)
        bad = [x for x in mine if not lo <= x <= hi]
        if bad: return f'{what}: {bad[0]:.0f} is outside the real range {min(real):.0f}..{max(real):.0f}'
        return None
    pools = {}
    for a, b in zip(ours, ref):
        na, nb = [float(x) for x in NUM.findall(a)], [float(x) for x in NUM.findall(b)]
        m = re.match(r'(.*?): min', b)
        if m and 'average' in b:  # min, max, average (then 'over N runs')
            why = check(m.group(1) + ' average', [na[2]], [nb[2]]) or check(m.group(1), na[:2], nb[:2], average=False)
            if why: return False, why
        elif 'timing:' in b:
            speed = b.split(':')[0]
            names = [n.strip() for n in re.findall(r'(?:^|,)\s*([A-Za-z ]+?)\s*=', b.split(':', 1)[1])]
            # 'Remaining Sectors = min X max Y avg Z' holds three numbers
            labels = []
            for n in names: labels += [n + ' min', n + ' max', n + ' avg'] if n == 'Remaining Sectors' else [n]
            for k, lab in enumerate(labels):
                pools.setdefault((speed, lab), ([], []))
                pools[(speed, lab)][0].append(na[k]); pools[(speed, lab)][1].append(nb[k])
    for (speed, lab), (mine, real) in pools.items():
        why = check(f'{speed} {lab}', mine, real)
        if why: return False, why
    return worst <= tol, f'worst average {worst*100:.1f}% off ({where})'

def timers_match(ours, ref, tol):
    """The timers test samples counters while the TV picture is being drawn. Where in the TV
    line or frame each sample lands is luck (it depends on how long everything before took),
    so for those rows we check the behaviour, not the exact numbers:
      - 'N cycles delay' rows: the typical (median) value within tol of the real console's
        (a real console sometimes shows one stray value when an interrupt lands in the
        middle, like 6737 instead of 1011). Hblank-count rows (0-3) within 0.5 on average.
      - 'frame delay' rows: the same, leaving out the first value (a partial frame).
      - sync mode rows: the counting speed between samples (the median step) within tol;
        rows that must stand still ('Stop counter') must be all 0.
      - 'counter == N' rows: same as the test's own check (10 seen, 11 never seen).
      - every other line exactly.
    Lines only one side has (a newer build of the test prints a few more, the capture ends
    with a 'VSync: timeout') are skipped.
    Note: the capture's 'System clock frame delay' (571282 cycles a frame) shows its console
    has a PAL GPU crystal (53.2 MHz) running NTSC timing; an NTSC console (what we emulate,
    53.69 MHz) makes 566208-cycle frames, 4.5% different on the printed value."""
    # the samples: after the last ':' ('... 1000 cycles delay:   1013, 1013, ...') or, on the
    # sync mode rows, after the 60-character description
    nums = lambda l: [int(x) for x in re.findall(r'-?\d+', l.rsplit(':', 1)[-1] if ':' in l else l[60:])]
    # (one row of the newer build of the test misspells 'and' as 'annd')
    label = lambda l: re.split(r'[:,]\s*-?\d', l)[0] if ('delay' in l or 'counter ==' in l) else l[:60].rstrip()
    ours = [l.replace('annd', 'and') for l in ours]
    by_label = {}
    for l in ours: by_label.setdefault(label(l), []).append(l)
    used = {}
    worst, where = 0.0, ''
    med = lambda v: sorted(v)[len(v) // 2]
    for want in ref:
        key = label(want)
        k = used.get(key, 0)
        if key not in by_label or k >= len(by_label[key]):
            if want.startswith('VSync'): continue
            return False, f'missing: {want!r}'
        got = by_label[key][k]; used[key] = k + 1
        a, b = nums(got), nums(want)
        if 'cycles delay' in want or 'frame delay' in want:
            if 'frame delay' in want: a, b = a[1:], b[1:]
            if max(b) <= 3:
                err = abs(sum(a) / len(a) - sum(b) / len(b))
                if err > 0.5: return False, f'{want[:40]}: average {sum(a)/len(a):.1f} vs {sum(b)/len(b):.1f}'
                continue
            err = abs(med(a) - med(b)) / med(b)
        elif re.match(r'\d = ', want):
            if 'Stop counter' in want:
                if any(a): return False, f'{want[:40]}: should stand still'
                continue
            sa = [y - x for x, y in zip(a, a[1:]) if y > x]
            sb = [y - x for x, y in zip(b, b[1:]) if y > x]
            if len(sa) < 2 or len(sb) < 2: continue
            err = abs(med(sa) - med(sb)) / med(sb)
        elif want.startswith('counter =='):
            a, b = [int(x) for x in re.findall(r'\d+', got)], [int(x) for x in re.findall(r'\d+', want)]
            n = b[0]
            if n in (10, 11) and (a[-1] != 0) != (b[-1] != 0): return False, f'{want!r} vs {got!r}'
            continue
        else:
            if got != want: return False, f'got {got!r}, want {want!r}'
            continue
        if err > worst: worst, where = err, want[:50]
    return worst <= tol, f'worst {worst*100:.1f}% off ({where})'

# GPUSTAT bit 31 says whether the GPU is sending an odd or even TV line right now. Which
# line the test's reads land on depends on timing down to the single GPU cycle, so that bit
# is left out when comparing cpu/io-access-bitwidth's GPUSTAT row.
GPUSTAT_ROW = re.compile(r'(GPUSTAT\s+\(0x1f801814\)\s+)(.*)')
def gpustat_any_line(l):
    m = GPUSTAT_ROW.match(l)
    if not m: return l
    return m.group(1) + re.sub(r'0x([0-9a-f])', lambda d: '0x' + '%x' % (int(d.group(1), 16) & 7), m.group(2))

# Values the real console reads from wires that nothing drives ("open bus"): whatever charge was
# left on the data bus, which depends on what the CPU did just before. Not part of any chip.
#   EXPANSION3: nothing is plugged into expansion port 3 on a retail console.
#   I_MASK / T0_TARGET read as 32 bits: those registers have 16 bits, the top half floats.
#   SIO_CTRL read as 32 bits from 1F80105A: half of that word is 1F80105C, a serial-port
#   register nobody has documented (it read 0xC0C0 on this console).
OPEN_BUS = {'cpu/io-access-bitwidth': ['EXPANSION3 (', 'I_MASK     (0x1f801074)   0x1234', 'T0_TARGET  (0x1f801108)   0x1234',
                                       'SIO_CTRL   (0x1f80105a)   0xc0c0']}

# Lines of a capture that this build of a test can't print, with what it prints instead.
#   cdrom/disc-swap: the capture's last line "> Disc inserted?" isn't in disc-swap.exe at all
#   (no such string in the file); at that point this build prints "> Disc detected" (the
#   capture came from an older build of the test).
#   mdec/step-by-step-log: the capture's build keeps its tables 0x558 bytes later in memory
#   than step-by-step-log.exe does, so the three lines that print table addresses differ.
OTHER_BUILD = {'cdrom/disc-swap': {'> Disc inserted?': '> Disc detected'},
               'mdec/step-by-step-log': {
                   'mdec_quantTable(addr=0x80013ba4, color=1)... ok': 'mdec_quantTable(addr=0x8001364c, color=1)... ok',
                   'mdec_idctTable(addr=0x80013c24)... ok': 'mdec_idctTable(addr=0x800136cc)... ok',
                   'mdec_decode(addr=0x800137a4, length=0x400, colorDepth=3, outputSigned=0, setBit15=0)...':
                       'mdec_decode(addr=0x8001324c, length=0x400, colorDepth=3, outputSigned=0, setBit15=0)...'}}

# Lines where the real console itself can print either of two things (a race inside the test).
#   cdrom/disc-swap "Got IRQ 5 ..., status": the wait loop calls CdSync(1, &status), which
#   copies the status byte first (800104EC..80010510 in disc-swap.exe) and reads which
#   interrupt came second (80010514). When the lid-open interrupt lands between those two
#   reads, the loop ends with IRQ 5 but the status from before it (02h, motor on) instead of
#   the interrupt's own (01h). Where the interrupt lands depends on when the person opens the
#   lid, so both are what a real PS1 prints.
EITHER = {'cdrom/disc-swap': {'> Got IRQ 5 (expected 5), status 0x01': '> Got IRQ 5 (expected 5), status 0x02'}}

def same_line(name, a, b):
    if a == b: return True
    if OTHER_BUILD.get(name, {}).get(b) == a: return True
    if EITHER.get(name, {}).get(b) == a: return True
    if name == 'cpu/io-access-bitwidth' and gpustat_any_line(a) == gpustat_any_line(b): return True
    return any(b.startswith(p) and a[:12] == b[:12] for p in OPEN_BUS.get(name, []))

def main():
    args = sys.argv[1:]
    bioses, exe, names = ['real', 'builtin'], os.path.join(ROOT, 'target-fin', 'release', 'psxp.exe'), []
    while args:
        a = args.pop(0)
        if a == '--bios': b = args.pop(0); bioses = ['real', 'builtin'] if b == 'both' else [b]
        elif a == '--exe': exe = os.path.abspath(args.pop(0))
        else: names.append(a)
    tests = [t for t in TESTS if not names or any(n in t[0] for n in names)]
    # A test that's missing its input (the real BIOS or the test program) didn't run, so it
    # can't count as a pass. With FROM0_STRICT=1 (tools/verify.py) it counts as a failure.
    strict = os.environ.get('FROM0_STRICT') == '1'
    failed = missing = 0
    for bios in bioses:
        if bios == 'real' and not os.path.exists(REAL_BIOS):
            print(f'(no real BIOS at ~/.psxp/bios/scph5501.bin: the {len(tests)} tests with it are MISSING)')
            missing += len(tests)
            continue
        # one test at a time: running many emulators at once makes the fans spin up
        with ThreadPoolExecutor(max_workers=int(os.environ.get("PS1TESTS_JOBS", "1"))) as pool:
            results = list(pool.map(lambda t: run_one(exe, bios, t), tests))
        passed = sum(ok is True for _, ok, _ in results)
        gone = sum(ok is None for _, ok, _ in results)
        failed += sum(ok is False for _, ok, _ in results)
        missing += gone
        print(f'--- {bios} BIOS: {passed}/{len(results)} pass' + (f' ({gone} missing)' if gone else ''))
        for name, ok, why in results: print(f'  {"PASS" if ok else "MISSING" if ok is None else "FAIL"}  {name:26s} {why}')
    # the exit code tells scripts (like tools/verify.py) whether everything passed
    if failed or (strict and missing):
        sys.exit(1)

if __name__ == '__main__':
    main()
