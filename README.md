# PSXP

> Part of **[fROM0](https://github.com/SamuelArther/fROM0)**, Samuel's family of from-scratch emulators: every console, built from zero. Website: https://samuelarther.github.io/fROM0/ · Status: **Beta** (playable, still closing its last gaps)

**PSXP (PSXperience)**: a from-scratch PlayStation emulator by Samuel. Part of the same family as
[Sprite0](https://github.com/SamuelArther/Sprite0), the NES emulator.

> Status: games run. Spyro the Dragon boots from the real disc, plays, and saves to its memory card
> with PSXP's own BIOS. With Sony's BIOS its memory card reads still break off (a known open bug, shown as a fail
> in [status.json](status.json)).
> Every test passes (see the scoreboard below).

## The goal

The same rules as Sprite0: our own code, accuracy proven by testing, and stable enough to trust.

## Planned features

- **Play real discs, live.** Put a PS1 disc in a CD/DVD drive and PSXP reads it straight off the disc,
  sector by sector, the way the console does.
- **Disc images too:** `.bin/.cue`, `.chd` and more.
- **Same simple command style as Sprite0:** pick a game from your terminal and it opens in its own window.
- **Memory cards and save states.**
- Xbox controllers, fullscreen, and a picture that looks like it did on a TV.

## Playing

**Download the beta:** ready-to-run builds (no Rust needed) are on the [Releases page](https://github.com/SamuelArther/psxp/releases). Windows has the full emulator; the Linux and macOS builds run headless for now.

```
psxp                      play the PS1 disc in your CD drive (if there is one)
psxp game.cue             or a disc image: .cue/.bin, .iso, .chd, .pbp, .m3u
psxp game.exe             or a PS1 program
```

Options: `--aspect 4:3|native`, `--bios builtin|FILE`, `--hidden`, `--frames N`, `--dump N,N`,
`--dump-dir DIR`, `--wav FILE`, `--mute`, `--uncapped`, `--vsync-lock`, `--stats`, `--press N:buttons,...`.

`--press` is for testing without touching the keyboard: `--press 2400:start,3000:cross+up,3500:F5`
holds those buttons for 6 frames starting at that frame (or presses that F key).

**Picture shape.** `--aspect 4:3` (the default) shows the picture the shape a TV did, so every game
fills a 4:3 screen and its pixels get squished or stretched to fit. `--aspect native` makes every PS1
pixel square instead ("non-squish"): Spyro's 512x240 picture shows up twice as wide as it is tall.
Press **F7** in the window to flip between the two. Screenshots from `--dump` are always the raw
pixels, whichever you pick.

**Speed and sound pitch.** PSXP runs games at exactly the real PS1's speed, 59.29 frames a second,
so the music and sound effects play at their true pitch. On a 60 Hz screen that means one frame
shows twice about every 1.4 seconds. `--vsync-lock` shows exactly one game frame per screen refresh
instead: perfectly smooth motion, but the game runs about 1.2% fast and its sound about 20 cents sharp.

| Key | What it does |
| --- | --- |
| F2 | Reset |
| F3 | The controller's ANALOG button |
| F6 | Swap to the game's next disc |
| F5 | Save state (one per game, in `~/.psxp/states/`) |
| F7 | Picture shape: 4:3 TV / native pixels |
| F9 | Load the save state |
| F11 or Alt+Enter | Fullscreen |
| Esc | Quit |

**Save states.** F5 saves the exact moment, F9 goes back to it. Each game gets its own
(named after the program on the disc, like `SCUS_942.28.state` for Spyro). A save state made by
any PSXP version loads in every later one: that promise is tested. Your memory cards are never
rolled back by loading a state.

**Memory cards.** Two cards, saved as `~/.psxp/memcards/card1.mcd` and `card2.mcd` (128 KB
each, the usual raw format other tools read too). PSXP writes a card to disk a second after the
game stops writing to it.

## Tests

Everything is checked by tests that compare against a real console:

| Suite | What it checks | Result |
| --- | --- | --- |
| `cargo test --release` | 85 unit tests: every chip, save states (replay pixel-for-pixel, old states keep loading), XA audio, memory cards, ... | 85 / 85 |
| `python tests/ps1tests.py` | 35 programs from the [ps1-tests](https://github.com/JaCzekanski/ps1-tests) collection (CPU, DMA, GPU drawing and timing, GTE, SPU, timers, MDEC video, CD-ROM timing, laser position and disc swap), compared with captures from a real PlayStation | 35 / 35 with Sony's BIOS, 35 / 35 with ours |
| `python tests/extra.py` | Peter Lemon's 31 CPU and GTE instruction tests (each draws PASS/FAIL against values from a real PS1) | 31 / 31 with Sony's BIOS, 31 / 31 with ours |
| `python tests/extra.py --amidog` | amidog's psxtest_cpu and psxtest_cpx: every CPU instruction, exceptions, interrupts, branch delay slots, bus errors, hardware breakpoints | 2 / 2 with Sony's BIOS, 2 / 2 with ours |
| `python tests/extra.py --amidog gte` | amidog's psxtest_gte: every GTE register, every GTE command's results and timing (slow: nearly 3 hours; the Sony BIOS run was checked in four parts with save states) | 1 / 1 with Sony's BIOS, 1 / 1 with ours |

Timing tests allow the real console's own wobble (a few % for the CPU/DMA/GPU/timers ones). The
CD-ROM drive is a little computer of its own, and the same measurement on the same console
comes out very differently each time (34,000 to 113,000 cycles for one of them), so that test
checks each measurement's average and that every value lands in the range the real drive showed.

The MDEC (video) tests are compared bit for bit (and `mdec/step-by-step-log`, which reads the
chip's status after every single word, line for line). `cdrom/getloc` asks where the laser is, which
on a real drive wobbles by a few sectors (it lands up to 8 sectors early after a seek), so
positions only have to be within 8 sectors. `cdrom/disc-swap` asks a person to open and close
the lid; the runner does that for it.

Left out, with the reason written next to them in `tests/ps1tests.py`: `timer-dump` needs a
console with a modified motherboard (a wire moved from the GPU to the CPU), and the ps1-tests
programs that have no real-console capture to compare with (`gpu/benchmark` and the
interactive SPU/pad tools).

BIOS screens: `python tests/shell.py` boots Sony's BIOS with no disc and checks that the Sony
logo is solid (no flicker, no stripes) on every frame while it zooms in, and that the menu's
text ("MEMORY CARD", "CD PLAYER", "MAIN MENU") is on screen on every frame for 200 frames.
Both run in 480-line interlaced mode, where the console draws into the half of the lines that
isn't on screen at that moment.

Games: `python tests/spyro.py` boots Spyro the Dragon from the real disc headless (no window),
goes to its "load game" screen and checks that every memory card read finishes, with Sony's
BIOS and with ours (it only reads the real drive between 10:00 and 23:00: drives are loud).
`python tests/gta1.py` boots Grand Theft Auto from its disc image with both BIOSes and checks
that the intro movies play (a moving picture on every frame checked, not a black screen).
`python tests/chd.py` unpacks every hunk of the same game's CHD file and checks it against the
SHA-1 fingerprints chdman stored in it (and, if you have it, against chdman's own extract,
sector by sector). Both skip if the game isn't there; game files are never part of the repo.

## What has to be built

| Part | What it is |
| --- | --- |
| CPU | MIPS R3000A, 33.8 MHz |
| GTE | The 3D math coprocessor |
| GPU | Draws the 2D and 3D graphics |
| SPU | Sound, 24 voices |
| CD-ROM | The disc drive controller |
| MDEC | Video playback decoder |
| DMA, timers, controllers, memory cards | Everything that connects it all |

PSXP comes with its own BIOS, written from scratch (`bios/`), so it runs without one. If you
put the one from your own console in `~/.psxp/bios/` PSXP uses that instead (`--bios builtin`
picks ours anyway). Give it one from anywhere else with `--bios FILE` and, if it's a real PS1
BIOS, PSXP keeps a copy in `~/.psxp/bios/` (the original stays where it is), so it keeps
working with no `--bios` even if you delete the file you downloaded. How it was made
clean-room: [CLEANROOM.md](CLEANROOM.md).

## How it's made

**Samuel is the author.** fROM0 and everything in it are his ideas: which consoles to build and in what order, the rules (every accuracy test must pass, a clean-room BIOS, no ROMs in the repo, sharp pixels, own-view netplay), the features, and the design. He reviews the results and catches the bugs.

The code is written with **[Claude Code](https://claude.com/claude-code)** (AI coding agents) working under his rules. A change only lands when the full test suite passes in a clean copy of the code. For the whole mission, see the **[fROM0 README](https://github.com/SamuelArther/fROM0#readme)**.

## License

**GPL-3.0** (see [LICENSE](LICENSE)). You're free to use, study, share and change it. If you share a version built on it, it has to stay under the GPL with its full source code, and it has to keep the "© fROM0, Samuel Arther 2026" copyright. Nobody can turn it into a closed-source product or pass it off as their own. The Zilla Slab font in `bios/art/` is under the SIL Open Font License (`bios/art/OFL.txt`).

---

© fROM0, Samuel Arther 2026
