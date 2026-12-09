# Clean-room record: the PSXP BIOS

This file says how PSXP's own PlayStation BIOS (the `bios/` folder) was made, what it was written
from, and how it was checked, so anyone can judge for themselves that it's clean-room.

## What it is

A PS1 can't start without its BIOS: a 512 KB ROM that sets up the hardware, provides the kernel
functions games call, shows the boot screens, and loads the game from the disc.

`bios/` is PSXP's own BIOS, written from scratch in Rust and built for the PS1's own CPU. It's a
real 512 KB ROM image (`bios/psxp-bios.bin`, built by `bios/mkrom`) that runs on the emulated PS1
exactly the way Sony's does. It has:

- reset and hardware setup, the exception handler (system calls, interrupt chains)
- the A0, B0 and C0 kernel function tables at their documented numbers: events, threads, root
  counters, C library functions, `printf`, memory allocation
- its own CD-ROM driver and ISO9660 file system reader, then `SYSTEM.CNF` and PS-EXE loading
- controllers and memory cards (`bu00:` / `bu10:` files)
- a boot log on the debug console, and its own boot screens and boot sound

`bios/psxp-bios.bin` is our own build output, not Sony's BIOS. If you put your own console's BIOS
in `~/.psxp/bios/`, PSXP uses that by default; `--bios builtin` picks ours anyway. Sony's BIOS is
not in this repository and never will be.

### The boot screen, sound and font

- The boot screen is Samuel's design. `bios/art/bootscreen.py` draws it as a list of real PS1
  GPU commands (`bios/art/bootscreen.bin`), so the emulated PS1 draws it itself.
- The boot sound and chime are our own, composed in `bios/art/bootsound.py` and stored in the
  PS1 sound chip's own format.
- The font is **Zilla Slab Bold** (© 2017 The Mozilla Foundation), used under the SIL Open Font
  License 1.1. The license is in `bios/art/OFL.txt`, next to the font file.

## What it was written from

Public descriptions of how a PS1 BIOS behaves: which kernel functions exist, their numbers, what
each one does, and where things live in memory. PSXP's main reference for the PS1 is **psx-spx**
(the public PlayStation specifications, originally by Martin Korth / nocash). The BIOS source
doesn't cite a document in every file, but it names its functions the way psx-spx does (for
example `B(08h) OpenEvent`, `A(9Fh) SetMemSize`). The hardware setup values come from the same
documentation (the memory control values are "the usual values documented for the PS1", as the
code says). The disc file system follows the public ISO9660 standard.

## What was never done

- Sony's BIOS was never disassembled or decompiled.
- Its code and data were never read, looked at or copied. Every function is our own code, and
  the boot screen, sound and kernel name ("PSXperience (PSXP) Native Kernel") are our own.
- The boot log's text is our own too. (Early versions borrowed three short phrases a real PS1
  prints on its debug console, "KERNEL SETUP!", "BOOTSTRAP LOADER" and "Execute !". On
  2026-12-09 they were replaced with our own wording: "PSXP kernel: setting up", "PSXP:
  loading the disc" and "PSXP: starting the game". No test or game looks at this text.)

Sony's BIOS was used only from the outside: the same test programs are run on both BIOSes, and
the results have to match a real PlayStation.

## How it was checked

From the test table in `README.md` on `main` (2026-12-09). Every test program runs twice, once on
Sony's BIOS and once on ours:

- `python tests/ps1tests.py`: **34 of 34** programs from the ps1-tests collection with Sony's
  BIOS, and **34 of 34** with ours (CPU, DMA, GPU, GTE, SPU, timers, MDEC, CD-ROM), compared with
  captures from a real PlayStation.
- `python tests/extra.py`: Peter Lemon's CPU and GTE tests, **31 of 31** on both.
- `python tests/extra.py --amidog`: amidog's psxtest_cpu and psxtest_cpx, **2 of 2** on both.
- `cargo test --release`: **82 of 82** unit tests.
- A real game boots from the real disc with our BIOS and saves to and loads from its memory card
  (`tests/spyro.py` checks the memory card reads with both BIOSes).
- The BIOS checks itself at power-on: it works out the CRC32 of the whole ROM and compares it with
  the one stored when it was built.

## The rule for AI agents

PSXP's code is written by AI coding agents (Claude Code) working under Samuel's rules. For
clean-room code the rule is: **an agent writing clean-room code is never given the real BIOS
bytes or a disassembly of it as input.** It gets the public documentation and black-box results
only.

---

© fROM0, Samuel Arther 2026
