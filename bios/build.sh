#!/bin/sh
# Rebuild the PSXP BIOS ROM (bios/psxp-bios.bin). Same as:
#   cargo run --release --manifest-path bios/mkrom/Cargo.toml
cd "$(dirname "$0")" && cargo run --release --manifest-path mkrom/Cargo.toml "$@"
