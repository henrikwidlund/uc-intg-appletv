#!/usr/bin/env bash
# Copyright (c) 2026 Henrik Widlund
# SPDX-License-Identifier: MPL-2.0
#
# Wraps the comments of the driver and of remote-sim at 100 columns. Stable
# rustfmt has no option for this, so the script uses nightly rustfmt. It also
# applies the normal rustfmt rules.
#
# Usage: tools/fmt-comments.sh [--check | --toolchain]
#
# --check changes no file. It shows the places to change and fails if there
# are any. CI and the pre-commit hook in .githooks run it with --check.
# --toolchain prints the nightly toolchain that the script uses.
#
# The nightly date is fixed, so that a new nightly rustfmt cannot change the
# result. Change it here on purpose. Install it with:
#   rustup toolchain install "$(tools/fmt-comments.sh --toolchain)" \
#     --profile minimal --component rustfmt
set -euo pipefail

toolchain=nightly-2026-12-18

usage() {
    echo "Usage: $0 [--check | --toolchain]" >&2
    exit 2
}

[ $# -le 1 ] || usage
check=()
case "${1-}" in
    "") ;;
    --check) check=(--check) ;;
    --toolchain)
        echo "$toolchain"
        exit 0
        ;;
    *) usage ;;
esac

cd "$(dirname "$0")/.."
status=0
for manifest in Cargo.toml tools/remote-sim/Cargo.toml; do
    cargo "+$toolchain" fmt --all --manifest-path "$manifest" ${check[@]+"${check[@]}"} -- \
        --config wrap_comments=true,comment_width=100 || status=1
done
exit "$status"
