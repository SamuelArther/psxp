# PSXP

**PSXP (PSXperience)**: a from-scratch PlayStation emulator by Samuel. Part of the same family as
[Sprite0](https://github.com/SamuelArther/Sprite0), the NES emulator.

> Status: just getting started. Nothing runs yet.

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
`--dump-dir DIR`, `--wav FILE`, `--mute`, `--uncapped`, `--stats`.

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

PSXP needs a PlayStation BIOS file to boot. It doesn't come with one. Use the one from your own console.

## License

Not decided yet.
