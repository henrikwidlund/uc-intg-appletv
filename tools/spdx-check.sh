#!/usr/bin/env bash
# Copyright (c) 2026 Henrik Widlund
# SPDX-License-Identifier: MPL-2.0
#
# Checks that each Rust source file of the repository names the MPL-2.0 license
# with an SPDX-License-Identifier line in its first 5 lines, so that a new file
# without the header fails CI. It checks the files that git knows, and new
# files that git does not ignore. CI runs it.
#
# Usage: tools/spdx-check.sh
set -euo pipefail

if [ $# -ne 0 ]; then
    echo "Usage: $0" >&2
    exit 2
fi

CDPATH= cd -- "$(dirname -- "$0")/.."
missing=0
while IFS= read -r -d '' file; do
    # A file that is deleted in the working tree is still known to git.
    [ -f "$file" ] || continue
    # awk reads only the first lines. head piped to grep -q can fail with
    # pipefail when grep ends first.
    if ! awk 'FNR > 5 { exit } /SPDX-License-Identifier: MPL-2\.0[[:space:]]*$/ { found = 1; exit }
        END { exit !found }' "$file"; then
        echo "$file: no SPDX-License-Identifier: MPL-2.0 line in the first 5 lines" >&2
        missing=1
    fi
done < <(git ls-files -z --cached --others --exclude-standard -- '*.rs')

if [ "$missing" != 0 ]; then
    echo "Add the header, for example:" >&2
    echo "  // Copyright (c) 2026 Your Name" >&2
    echo "  // SPDX-License-Identifier: MPL-2.0" >&2
    exit 1
fi
