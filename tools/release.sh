#!/usr/bin/env bash
# Makes a release: moves the [Unreleased] section of CHANGELOG.md to the
# given version, commits, tags and pushes main and the tag.
#
# Usage: tools/release.sh [--dry-run] 1.2.0   (or v1.2.0, 1.2.0-pre01)
#        tools/release.sh --check-tag v1.2.0
#        tools/release.sh --check-notes v1.2.0 [<file>]
#
# --dry-run shows the change to CHANGELOG.md and changes nothing. The checks
# of the branch and the working tree only warn.
#
# --check-tag only checks the format and the length of a tag and changes
# nothing. The release and Docker workflows use it, so that a tag pushed by
# hand gets the same checks.
#
# --check-notes checks the tag like --check-tag, and that CHANGELOG.md has a
# section with text for its version. It changes nothing. With <file>, it writes
# the text of the section to that file. It needs no git state and no network.
# The release and Docker workflows use it, so that a tag without release notes
# gets no release and no Docker image.
#
# For a stable version, the sections of its pre-releases (1.2.0-*) are merged
# with [Unreleased] into one section, ordered by heading, and then removed.
# The editor ($VISUAL, $EDITOR or vi) opens before the commit, so that you can
# clean up the text. Save an empty section or exit the editor with an error
# to stop. The script asks before it pushes.
set -euo pipefail
start_dir=$PWD
cd "$(dirname "$0")/.."

# In GitHub Actions, the error also shows on the summary page of the run.
die() {
    if [ "${GITHUB_ACTIONS:-}" = true ]; then
        echo "::error::$*" >&2
    else
        echo "error: $*" >&2
    fi
    exit 1
}

dry_run=0
check_tag=0
check_notes=0
case "${1:-}" in
--dry-run)
    dry_run=1
    shift
    ;;
--check-tag)
    check_tag=1
    shift
    ;;
--check-notes)
    check_notes=1
    shift
    ;;
esac
# Only --check-notes takes a second argument, the file for the notes.
[ $# -eq 1 ] || { [ "$check_notes" = 1 ] && [ $# -eq 2 ]; } ||
    die "usage: tools/release.sh [--dry-run] <version> | --check-tag <tag> |" \
        "--check-notes <tag> [<file>]"
[ "$check_tag" = 0 ] && [ "$check_notes" = 0 ] || [[ "$1" == v* ]] ||
    die "the tag '$1' does not start with v"
version="${1#v}"
tag="v$version"
# A semantic version without build metadata: no leading zeros in numbers, no empty parts.
num='(0|[1-9][0-9]*)'
pre_part="($num|[0-9]*[A-Za-z-][0-9A-Za-z-]*)"
[[ "$version" =~ ^$num\.$num\.$num(-$pre_part(\.$pre_part)*)?$ ]] ||
    die "'$1' is not a semantic version like 1.2.0 or 1.2.0-pre01" \
        "(no leading zeros, no build metadata)"
stable=1
[[ "$version" == *-* ]] && stable=0
# An install archive allows a version of at most 20 characters. Dev builds add g<hash> (pre-release)
# or -g<hash> (stable) with at least 4 hash characters, see .github/workflows/build.yml.
max_length=$((stable ? 14 : 15))
[ ${#version} -le $max_length ] ||
    die "'$version' is longer than $max_length characters, so dev builds after it" \
        "do not fit the 20 characters an install archive allows"
[ "$check_tag" = 0 ] || exit 0

changelog=CHANGELOG.md
# Writes the text of the section for the version to the file $1, without the
# heading. Stops when the section is missing or has no text.
write_notes() {
    local status=0
    [ -r "$changelog" ] || die "$changelog could not be read"
    awk -v head="## [$version]" '
        /^## \[/ { if (found) exit; if (index($0, head) == 1) { found = 1; next } }
        # Link lines like `[1.0.0]: https://...` are not part of a section.
        /^\[[^]]+\]: / { next }
        found
        END { if (!found) exit 3 }
    ' "$changelog" >"$1" || status=$?
    [ "$status" != 3 ] || die "$changelog has no section for $version"
    [ "$status" = 0 ] || die "$changelog could not be read"
    # grep reads a file, not a pipe: a writer that grep -q leaves early would
    # fail the pipe.
    grep -q '[^[:space:]]' "$1" || die "the section for $version in $changelog is empty"
}
if [ "$check_notes" = 1 ]; then
    notes=$(mktemp)
    trap 'rm -f "$notes"' EXIT
    write_notes "$notes"
    if [ $# -eq 2 ]; then
        # A relative path is from the folder of the caller.
        case "$2" in
        /*) notes_file=$2 ;;
        *) notes_file=$start_dir/$2 ;;
        esac
        cat "$notes" >"$notes_file"
    fi
    exit 0
fi

# Stops the release. In a dry run, only warns.
check_failed() {
    if [ "$dry_run" = 1 ]; then
        echo "warning: $*" >&2
    else
        die "$*"
    fi
}
[ "$(git branch --show-current)" = main ] || check_failed "not on main"
[ -z "$(git status --porcelain)" ] || check_failed "the working tree has changes"
git fetch --quiet origin main || die "git fetch of origin main failed"
git merge-base --is-ancestor origin/main HEAD || check_failed "main is behind origin/main"
! git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null || die "tag $tag exists"
[ -z "$(git ls-remote --tags origin "refs/tags/$tag")" ] || die "tag $tag exists on origin"
grep -q '^## \[Unreleased\]' "$changelog" || die "$changelog has no [Unreleased] section"
! grep -qF "## [$version]" "$changelog" || die "$changelog has a section for $version"

# The repository URL, from the [Unreleased] link line.
repo_url=$(sed -n 's|^\[Unreleased\]: \(.*\)/compare/.*|\1|p' "$changelog")
[ -n "$repo_url" ] || die "$changelog has no [Unreleased] compare link"

tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
restore() {
    if ! git diff --quiet HEAD -- "$changelog"; then
        cp "$changelog" "$tmp"
        echo "Stopped. Your $changelog text is in $tmp" >&2
    else
        rm -f "$tmp"
    fi
    git checkout --quiet HEAD -- "$changelog"
}
awk -v version="$version" -v stable="$stable" -v date="$(date +%F)" -v url="$repo_url" '
    function flush_links() {
        if (links_done) return
        links_done = 1
        print "[Unreleased]: " url "/compare/v" version "...HEAD"
        print "[" version "]: " url "/releases/tag/v" version
    }
    # Adds one line to the bucket of the current heading. Blank lines at the
    # start and end of each part are dropped.
    function add(line,    b) {
        b = heading
        if (line ~ /^[[:space:]]*$/) {
            if (b in text) blanks[b]++
            return
        }
        if (!(b in text)) {
            text[b] = ""
            order[++n_order] = b
        } else {
            if (blanks[b] > 0 && !new_part[b]) text[b] = text[b] "\n"
            text[b] = text[b] "\n"
        }
        text[b] = text[b] line
        blanks[b] = 0
        new_part[b] = 0
    }
    function start_part(    k) {
        heading = ""
        for (k in text) new_part[k] = 1
    }
    BEGIN { state = "head" }

    /^\[[^]]+\]: / {
        name = substr($0, 2, index($0, "]") - 2)
        if (name == "Unreleased") next
        if (stable && index(name, version "-") == 1) next
        if (state == "merge") {
            print_merged()
            state = "other"
        }
        flush_links()
        print
        next
    }

    /^## \[/ {
        name = substr($0, 5, index($0, "]") - 5)
        if (name == "Unreleased") {
            state = "merge"
            start_part()
            next
        }
        if (stable && index(name, version "-") == 1) {
            state = "merge"
            pres[++n_pres] = name
            start_part()
            next
        }
        if (state != "other") print_merged()
        state = "other"
        print
        next
    }

    state == "merge" {
        if ($0 ~ /^### /) {
            heading = substr($0, 5)
            if (heading in text) new_part[heading] = 1
            next
        }
        add($0)
        next
    }
    { print }

    function print_merged(    i, j, h, known, n_known, done) {
        if (merged) return
        merged = 1
        if (n_order == 0) {
            print "error: no notes to release" > "/dev/stderr"
            failed = 1
            exit 1
        }
        print "## [Unreleased]"
        print ""
        print "## [" version "] - " date
        print ""
        if (n_pres == 1) {
            print "The notes of the pre-release `" pres[1] "` are in the [GitHub releases](" url "/releases)."
            print ""
        } else if (n_pres > 1) {
            print "The notes of the pre-releases `" pres[n_pres] "` to `" pres[1] "` are in the [GitHub releases](" url "/releases)."
            print ""
        }
        if ("" in text) {
            print text[""]
            print ""
        }
        n_known = split("Added Changed Deprecated Removed Fixed Security", known, " ")
        for (i = 1; i <= n_known; i++) {
            h = known[i]
            if (h in text) {
                print "### " h
                print ""
                print text[h]
                print ""
                done[h] = 1
            }
        }
        for (j = 1; j <= n_order; j++) {
            h = order[j]
            if (h == "" || h in done) continue
            print "### " h
            print ""
            print text[h]
            print ""
        }
    }

    END {
        if (failed) exit 1
        if (state != "other") print_merged()
        flush_links()
    }
' "$changelog" >"$tmp"

if [ "$dry_run" = 1 ]; then
    git --no-pager diff --no-index -- "$changelog" "$tmp" || true
    echo "Dry run: nothing changed. A release would commit 'Release $tag', add tag $tag and push."
    exit 0
fi

trap restore EXIT
cp "$tmp" "$changelog"

"${VISUAL:-${EDITOR:-vi}}" "$changelog" || die "editor exited with an error"

# The same check as --check-notes, which the workflows run for the pushed tag.
write_notes "$tmp"

git --no-pager diff --stat -- "$changelog"
git add -- "$changelog"
git commit --quiet -m "Release $tag"
trap - EXIT
rm -f "$tmp"
git tag "$tag"
echo "Made commit $(git rev-parse --short HEAD) and tag $tag."

read -r -p "Push main and $tag to origin? Type y and Enter to push, Enter alone to stop: " answer
if [ "$answer" != y ]; then
    echo "Not pushed. To push: git push --atomic origin main refs/tags/$tag"
    echo "To undo: git tag -d $tag && git reset --hard HEAD~1"
    exit 0
fi
git push --atomic origin main "refs/tags/$tag"
