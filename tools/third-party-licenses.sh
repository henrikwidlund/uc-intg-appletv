#!/usr/bin/env bash
# Copyright (c) 2026 Henrik Widlund
# SPDX-License-Identifier: MPL-2.0
#
# Writes THIRD-PARTY-LICENSES.md: the licenses of the crates in the driver,
# from Cargo.lock, about.toml and about.hbs (cargo about). The release
# archives and the Docker image contain this file. Run the script after a
# change of Cargo.lock, Cargo.toml, about.toml, about.hbs or the version
# below, for example in a Dependabot pull request. tools/update-locks.sh runs
# it. It downloads some license files from GitHub (see about.toml).
#
# Usage: tools/third-party-licenses.sh [--check | --version]
#
# --check changes no file. It fails if THIRD-PARTY-LICENSES.md is not up to
# date. CI runs it with --check.
# --version prints the cargo-about version that the script needs.
#
# The version is pinned, so that a new cargo-about cannot change the result.
# Change it here on purpose. Install it with:
#   cargo install --locked --features cli \
#     "cargo-about@$(tools/third-party-licenses.sh --version)"
set -euo pipefail

version=0.9.2

usage() {
    echo "Usage: $0 [--check | --version]" >&2
    exit 2
}

[ $# -le 1 ] || usage
check=0
case "${1-}" in
    "") ;;
    --check) check=1 ;;
    --version)
        echo "$version"
        exit 0
        ;;
    *) usage ;;
esac

CDPATH= cd -- "$(dirname -- "$0")/.."
installed=$(cargo about --version 2>/dev/null || true)
if [ "$installed" != "cargo-about $version" ]; then
    echo "cargo-about $version is needed, found: ${installed:-none}. The comment at the" \
        "top of tools/third-party-licenses.sh says how to install it." >&2
    exit 1
fi

file=THIRD-PARTY-LICENSES.md
raw=$(mktemp)
new=$(mktemp)
trap 'rm -f "$raw" "$new"' EXIT
cargo about generate --locked -o "$raw" about.hbs
# Some license texts have CRLF line ends. Remove the CR, so that the file has
# LF only on every system.
sed $'s/\r$//' "$raw" >"$new"
# A generic license text with a placeholder in place of the copyright line
# means that an entry in about.toml no longer applies, a download failed, or
# a new crate needs an entry.
# The generic ISC text has the copyright line of the Internet Systems
# Consortium in place of a placeholder. The generic Zlib text has no
# copyright line at all, so this check does not catch it.
if grep -nE '<year>|<owner>|<copyright holders>|Internet Systems Consortium' "$new" >&2; then
    echo "The license list has generic copyright lines. Check the" \
        "warnings of cargo about and the entries in about.toml. A download" \
        "from GitHub may have failed, or a new crate needs an entry." >&2
    exit 1
fi
if [ "$check" = 0 ]; then
    cat "$new" >"$file"
    exit 0
fi
if ! diff -u "$file" "$new"; then
    echo "$file is not up to date. Run tools/third-party-licenses.sh." >&2
    exit 1
fi
