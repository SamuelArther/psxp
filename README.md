# PSXP

**PSXP (PSXperience)**: a from-scratch PlayStation emulator by Samuel. Part of the same family as
[Sprite0](https://github.com/SamuelArther/Sprite0), the NES emulator.

> Status: games run. Spyro the Dragon boots from the real disc, plays, and saves to its memory card.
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

```
psxp                      play the PS1 disc in your CD drive (if there is one)
psxp game.cue             or a disc image: .cue/.bin, .iso, .chd, .pbp, .m3u
psxp game.exe             or a PS1 program
```

Options: `--aspect 4:3|native`, `--bios builtin|FILE`, `--hidden`, `--frames N`, `--dump N,N`,
`--dump-dir DIR`, `--wav FILE`, `--mute`, `--uncapped`, `--stats`, `--press N:buttons,...`.

`--press` is for testing without touching the keyboard: `--press 2400:start,3000:cross+up,3500:F5`
holds those buttons for 6 frames starting at that frame (or presses that F key).

**Picture shape.** `--aspect 4:3` (the default) shows the picture the shape a TV did, so every game
fills a 4:3 screen and its pixels get squished or stretched to fit. `--aspect native` makes every PS1
pixel square instead ("non-squish"): Spyro's 512x240 picture shows up twice as wide as it is tall.
Press **F7** in the window to flip between the two. Screenshots from `--dump` are always the raw
pixels, whichever you pick.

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
| `cargo test --release` | 81 unit tests: every chip, save states (replay pixel-for-pixel, old states keep loading), XA audio, memory cards, ... | 81 / 81 |
| `python tests/ps1tests.py` | 26 programs from the [ps1-tests](https://github.com/JaCzekanski/ps1-tests) collection (CPU, DMA, GPU drawing and timing, GTE, SPU, timers, CD-ROM timing), compared with captures from a real PlayStation | 26 / 26 with Sony's BIOS, 26 / 26 with ours |

Timing tests allow the real console's own wobble (a few % for the CPU/DMA/GPU/timers ones). The
CD-ROM drive is a little computer of its own, and the same measurement on the same console
comes out very differently each time (34,000 to 113,000 cycles for one of them), so that test
checks each measurement's average and that every value lands in the range the real drive showed.

Not on the scoreboard yet (being worked on): the MDEC video tests (`mdec/4bit` and `mdec/8bit`
match the real console exactly; `mdec/frame` is off by 1 in a few hundred pixels), and the
CD-ROM tests `cdrom/getloc` and `cdrom/disc-swap`.

Games are checked by hand, headless (no window): Spyro the Dragon from the real disc boots to
the title, makes its save file on a fresh memory card, and finds it again after a restart, with
Sony's BIOS and with ours.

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
picks ours anyway).

## License

Not decided yet.
