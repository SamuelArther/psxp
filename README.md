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
