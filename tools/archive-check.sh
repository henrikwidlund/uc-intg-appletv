#!/usr/bin/env bash
# Copyright (c) 2026 Henrik Widlund
# SPDX-License-Identifier: MPL-2.0
#
# Reads a release archive back and checks that it has exactly the expected
# files, so that a broken or incomplete archive fails the build before it is
# uploaded. Folders are not checked: give the files in them, for example
# bin/driver. CI runs it after each archive is packed.
#
# Usage: tools/archive-check.sh ARCHIVE FILE...
#
# ARCHIVE is a .tar.gz or a .zip file. A .zip file is read with 7z, which the
# Windows runners of CI have.
set -euo pipefail

if [ $# -lt 2 ]; then
    echo "Usage: $0 ARCHIVE FILE..." >&2
    exit 2
fi
archive=$1
shift

case "$archive" in
    *.tar.gz) listed=$(tar -tzf "$archive") ;;
    # Each entry has a "Path = " line and then a "Folder = " line, with "+" for
    # a folder. The lines about the archive itself have no "Folder = " line.
    # 7z on Windows can end its lines with CR LF.
    *.zip)
        # The list reads only the index of the zip file. The test reads the data
        # and checks it, as tar does for a .tar.gz file.
        7z t "$archive" >/dev/null
        listed=$(7z l -slt "$archive" | tr -d '\r' | awk '
            /^Path = / { path = substr($0, 8) }
            /^Folder = / { if ($3 != "+") print path }
        ' | tr '\\' '/')
        ;;
    *)
        echo "$archive: not a .tar.gz or .zip file" >&2
        exit 2
        ;;
esac
# One path per line, without a leading ./ and without folders.
actual=$(printf '%s\n' "$listed" | sed -e 's|^\./||' -e '/^$/d' -e '/\/$/d' | LC_ALL=C sort)
expected=$(printf '%s\n' "$@" | LC_ALL=C sort)

if [ "$actual" != "$expected" ]; then
    echo "$archive does not have the expected files." >&2
    # diff fails when the lists differ: || true keeps the script going.
    { diff <(echo "$expected") <(echo "$actual") || true; } |
        sed -n 's/^</missing:/p; s/^>/extra:  /p' >&2
    exit 1
fi
echo "$archive has the expected files:"
echo "$actual"
