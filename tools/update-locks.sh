#!/usr/bin/env bash
# Updates Cargo.lock and tools/remote-sim/Cargo.lock. After an update of
# Cargo.lock, it writes THIRD-PARTY-LICENSES.md with
# tools/third-party-licenses.sh, which needs cargo-about.
#
# Usage: update-locks.sh [OPTIONS] [CRATE]...
#
# A crate is a name, optionally with `@version`, given bare or with
# `-p`, `-pNAME`, `-p=NAME`, `--package` or `--package=NAME`. Each lock
# file gets only the crates it has. A lock file that has none of the
# given crates is not updated. Without crates, all crates in both lock
# files are updated. The script fails when a lock file is missing or a
# crate is in no lock file. Only the name is checked: if a lock file has
# the crate at another version, or at more than one version without
# `@version`, cargo fails and the script stops. If the second
# `cargo update` fails, Cargo.lock may already be updated, and
# THIRD-PARTY-LICENSES.md is not written. If
# tools/third-party-licenses.sh fails, the lock files are updated and
# the license list is not. The value of `-p`, `--package` and
# `--precise` must not start with `-`.
#
# Options, passed to each `cargo update` call that runs:
#   -n, --dry-run       do not write the lock files or the license list
#   --precise VER       update the crate to VER (needs exactly one
#                       crate); `--precise=VER` also works
#   --recursive         also update the dependencies of the crates
#   -v, -vv, --verbose  more output
#   -q, --quiet         less output
# `--` is ignored. Other options are rejected.
set -euo pipefail
CDPATH= cd -- "$(dirname -- "$0")/.."
for lock in Cargo.lock tools/remote-sim/Cargo.lock; do
    [[ -f $lock ]] || { echo "$lock is missing" >&2; exit 1; }
done

# Succeeds when lock file $1 has a package named $2.
has_crate() { grep -qxF "name = \"$2\"" "$1"; }

# Fails unless option $1 has a value: $3 is the argument count, $4 the
# next argument. $2 names the value in the error text.
need_value() {
    (($3 >= 2)) && [[ $4 != -* ]] || { echo "$1 needs $2" >&2; exit 1; }
}

opts=()
root_crates=()
sim_crates=()
packages=0
precise=0
dry=0
while (($#)); do
    case $1 in
        -p | --package)
            need_value "$1" "a crate name" $# "${2-}"
            spec=$2
            shift 2
            ;;
        --package=*) spec=${1#--package=}; shift ;;
        -p=*) spec=${1#-p=}; shift ;;
        -p*) spec=${1#-p}; shift ;;
        --precise)
            need_value "$1" "a version" $# "${2-}"
            opts+=("$1" "$2")
            precise=1
            shift 2
            continue
            ;;
        --precise=*) opts+=("$1"); precise=1; shift; continue ;;
        -n | --dry-run) opts+=("$1"); dry=1; shift; continue ;;
        --recursive | -v | -vv | --verbose | -q | --quiet)
            opts+=("$1")
            shift
            continue
            ;;
        --) shift; continue ;;
        -*) echo "$1 is not supported" >&2; exit 1 ;;
        *) spec=$1; shift ;;
    esac
    name=${spec%%@*}
    [[ -n $name ]] || { echo "empty crate name" >&2; exit 1; }
    packages=$((packages + 1))
    found=0
    if has_crate Cargo.lock "$name"; then
        root_crates+=(-p "$spec")
        found=1
    fi
    if has_crate tools/remote-sim/Cargo.lock "$name"; then
        sim_crates+=(-p "$spec")
        found=1
    fi
    ((found)) || { echo "$name is in no lock file" >&2; exit 1; }
done
if ((precise && packages != 1)); then
    echo "--precise needs exactly one crate" >&2
    exit 1
fi

# Without crates, cargo update updates all crates.
if ((packages == 0 || ${#root_crates[@]} > 0)); then
    cargo update ${opts[@]+"${opts[@]}"} ${root_crates[@]+"${root_crates[@]}"}
    root_updated=1
fi
if ((packages == 0 || ${#sim_crates[@]} > 0)); then
    cargo update --manifest-path tools/remote-sim/Cargo.toml \
        ${opts[@]+"${opts[@]}"} ${sim_crates[@]+"${sim_crates[@]}"}
fi

# The license list follows Cargo.lock. A dry run writes no file.
if ((${root_updated-0} && !dry)); then
    tools/third-party-licenses.sh
fi
