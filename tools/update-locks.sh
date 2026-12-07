#!/bin/sh
# Updates Cargo.lock and tools/remote-sim/Cargo.lock. Arguments go to both
# `cargo update` calls, for example `-p serde_json`.
set -eu
cd "$(dirname "$0")/.."
cargo update "$@" || {
    echo "Cargo.lock not updated. Is each -p crate in it?" >&2
    exit 1
}
cargo update --manifest-path tools/remote-sim/Cargo.toml "$@" || {
    echo "tools/remote-sim/Cargo.lock not updated. Is each -p crate in it?" >&2
    exit 1
}
