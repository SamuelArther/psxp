# Spyro memory card regression test (needs the real Spyro the Dragon disc in a CD drive).
#
#   python tests/spyro.py [--bios real|builtin|both] [--drive D:] [--card PATH]
#
# What went wrong before (see ACK_LOW_TIME in src/pad.rs): Spyro reads the memory card while
# the CD-ROM is busy too, and with a 100-cycle /ACK pulse about half the boots lost a
# "got it" from the BIOS, so a card read timed out and Spyro said there was no save file.
#
# This boots Spyro headless (no window, no sound) with a memory card that has a Spyro save on
# it, goes through the title screen to the "load game" screen, and checks every memory card
# read in the controller-port log (PSXP_PADLOG=1): each one must run all the way to the
# card's final 'G' (47h, "good") byte.
#
# The disc and the card file are never part of the repo. The card should be a copy of one
# Spyro saved to; by default ~/.psxp/tests/spyro-card1.mcd. It's copied first, so the test
# never changes it.
import os, re, shutil, subprocess, sys, tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, 'target-fin', 'release', 'psxp.exe')
REAL_BIOS = os.path.join(os.path.expanduser('~'), '.psxp', 'bios', 'scph5501.bin')
# when to press buttons (frame numbers): the title screen comes up later with Sony's BIOS
# (its boot animation is longer)
PRESSES = {'real': '2400:start,2700:start,3150:cross', 'builtin': '2000:start,2300:start,2600:start,2900:cross'}
FRAMES = 3500

def card_reads(log):
    """Every memory card read in the port log, as (sector, bytes exchanged, last byte back).
    A read is 140 bytes: 81 (card, wake up), 52 ('R'), 2 ID bytes, the sector number (2
    bytes), 4 status bytes, 128 data bytes, a checksum and the end byte, 'G' when all went
    well. Apart from the sector number the console only sends 00 after the 52, so a new 81 or
    01 (controller) means the read was given up on."""
    ev = [(int(a, 16), int(b, 16)) for a, b in re.findall(r'\[pad\] port \d sent ([0-9a-f]{2}) got ([0-9a-f]{2})', log)]
    reads, i = [], 0
    while i < len(ev):
        if ev[i][0] == 0x81 and i + 1 < len(ev) and ev[i + 1][0] == 0x52:
            n = 1
            while n < 140 and i + n < len(ev) and not (n not in (4, 5) and ev[i + n][0] in (0x81, 0x01)):
                n += 1
            sector = ev[i + 4][0] << 8 | ev[i + 5][0] if n > 5 else -1
            reads.append((sector, n, ev[i + n - 1][1]))
            i += n
        else:
            i += 1
    return reads

def run(bios, drive, card):
    with tempfile.TemporaryDirectory() as tmp:
        c1, c2 = os.path.join(tmp, 'c1.mcd'), os.path.join(tmp, 'c2.mcd')
        shutil.copy(card, c1)
        env = dict(os.environ, PSXP_HIDDEN='1', PSXP_PADLOG='1', PSXP_MCD1=c1, PSXP_MCD2=c2)
        args = [EXE, '--hidden', '--uncapped', '--frames', str(FRAMES), '--press', PRESSES[bios]]
        if bios == 'builtin': args += ['--bios', 'builtin']
        else: args += ['--bios', REAL_BIOS]
        r = subprocess.run(args + [drive], capture_output=True, env=env, timeout=1800, cwd=ROOT)
        log = r.stdout.decode('utf-8', 'replace') + r.stderr.decode('utf-8', 'replace')
    reads = card_reads(log)
    bad = [x for x in reads if x[1] != 140 or x[2] != 0x47]
    if not reads: return False, 'Spyro never read the memory card (is the Spyro disc in the drive?)'
    if bad: return False, f'{len(bad)} of {len(reads)} card reads broke off, first: sector {bad[0][0]:#x} after {bad[0][1]} bytes'
    return True, f'all {len(reads)} memory card reads finished'

def main():
    args = sys.argv[1:]
    bioses, drive = ['real', 'builtin'], 'D:'
    card = os.path.join(os.path.expanduser('~'), '.psxp', 'tests', 'spyro-card1.mcd')
    while args:
        a = args.pop(0)
        if a == '--bios': b = args.pop(0); bioses = ['real', 'builtin'] if b == 'both' else [b]
        elif a == '--drive': drive = args.pop(0)
        elif a == '--card': card = args.pop(0)
    if not os.path.exists(card): print(f'no memory card with a Spyro save at {card}'); sys.exit(1)
    # a real drive is loud: only in the daytime (10:00 to 23:00 on this computer's clock)
    import datetime
    if len(drive.rstrip('\\/')) == 2 and not 10 <= datetime.datetime.now().hour < 23:
        print('not reading the real CD drive at night (10:00-23:00 only)'); sys.exit(1)
    ok_all = True
    for bios in bioses:  # one at a time (one emulator running at once)
        ok, why = run(bios, drive, card)
        ok_all &= ok
        print(f'  {"PASS" if ok else "FAIL"}  spyro memory card ({bios} BIOS): {why}')
    sys.exit(0 if ok_all else 1)

if __name__ == '__main__':
    main()
