#!/bin/sh
# Rebuild the PSXP BIOS ROM (bios/psxp-bios.bin):
#  1. art/bootscreen.py packs the boot screens + sounds into art/bootscreen.bin
#     (needs Python with Pillow; bootscreen.bin is checked in, so this step can be skipped)
#  2. mkrom builds the kernel and makes the 512 KB ROM
cd "$(dirname "$0")" || exit 1
(cd art && python bootscreen.py --rom bootscreen.bin) || echo "(couldn't run bootscreen.py, using the bootscreen.bin that's there)"
cargo run --release --manifest-path mkrom/Cargo.toml "$@"
