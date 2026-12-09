# CHD reader regression test, on Samuel's GTA 1 disc image (a real chdman CHD v5 with the
# cdlz, cdzl and cdfl codecs, 11 tracks).
#
#   python tests/chd.py [--exe path/to/psxp.exe]
#
# What went wrong before: chdman removes the error-correction bytes (ECC) from data sectors
# it can rebuild, and we rebuilt them wrong for Mode 2 sectors (every PS1 data sector):
# Mode 2 ECC is worked out as if the sector's 4 address bytes were zero. So the very first
# hunk with game data failed its checksum ("CHD hunk 2 is damaged").
#
# Two checks:
#   1. `psxp --disc X.chd --verify` unpacks EVERY hunk (each checks its own CRC) and checks
#      the SHA-1 fingerprints in the CHD's header: one of the data, one of data + track list.
#   2. If you have chdman's own extract of the same CHD (chdman extractcd -i X.chd -o
#      gta1.cue), every sector and the track list must match it exactly.
#
# The game files are never part of the repo. Where they are:
#   PSXP_GTA1_CHD  the .chd  (default: ~/Games/PS1/Grand Theft Auto (USA).chd)
#   PSXP_GTA1_CUE  chdman's extract (optional; check 2 is skipped without it)
# If the .chd isn't there, the test says SKIP and passes.
import os, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = os.path.join(ROOT, 'target-fin', 'release', 'psxp.exe')
CHD = os.environ.get('PSXP_GTA1_CHD', os.path.join(os.path.expanduser('~'), 'Games', 'PS1', 'Grand Theft Auto (USA).chd'))
CUE = os.environ.get('PSXP_GTA1_CUE', '')

def run(*args):
    r = subprocess.run([EXE, *args], capture_output=True, text=True, cwd=ROOT, timeout=1200)
    return r.returncode, (r.stdout + r.stderr).strip()

def main():
    global EXE
    if sys.argv[1:2] == ['--exe']: EXE = os.path.abspath(sys.argv[2])
    if not os.path.exists(CHD):
        print(f'SKIP  no CHD at {CHD} (set PSXP_GTA1_CHD)'); return
    code, out = run('--disc', CHD, '--verify')
    if code != 0 or not out.startswith('OK'):
        print(f'FAIL  verify: {out}'); sys.exit(1)
    print(f'PASS  {out}')
    if not CUE or not os.path.exists(CUE):
        print('SKIP  no chdman extract to compare with (set PSXP_GTA1_CUE)'); return
    code, out = run('--disc', CHD, '--compare', CUE)
    if not out.startswith('same'):
        print(f'FAIL  compare with {os.path.basename(CUE)}: {out}'); sys.exit(1)
    print(f'PASS  every sector matches chdman\'s extract: {out}')

if __name__ == '__main__':
    main()
