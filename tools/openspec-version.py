#!/usr/bin/env python3
# Copyright (c) 2026 Unfolded Circle ApS and/or its affiliates. <hello@unfoldedcircle.com>
# Copyright (c) 2026 Henrik Widlund
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# This file is a copy of tools/openspec-version.py of the UC Rust integration library, with local
# changes. Under the MIT License, its notice follows:
#
# Permission is hereby granted, free of charge, to any person obtaining a copy
# of this software and associated documentation files (the "Software"), to deal
# in the Software without restriction, including without limitation the rights
# to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
# copies of the Software, and to permit persons to whom the Software is
# furnished to do so, subject to the following conditions:
#
# The above copyright notice and this permission notice shall be included in all
# copies or substantial portions of the Software.
#
# THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
# IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
# FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
# AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
# LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
# OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
# SOFTWARE.
"""Checks the pinned version of the OpenSpec CLI. See openspec/README.md.

Every command in the repository runs the CLI as `npx <package>@<version>` with the same version, so a
new OpenSpec release changes nothing until it is adopted on purpose:

  (no option)        every command names a version, the same one, and none uses a tag such as
                     `latest`
  --latest           also fail when the npm registry has a newer release than the pinned one
  --set <version>    change the version in every command (when adopting a release)

Archived OpenSpec changes are not changed, so they are not checked. This script and files that
git ignores are not checked either. In GitHub Actions a failure is also written as an error
annotation and to the job summary.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import urllib.request

PACKAGE = '@fission-ai/openspec'
REGISTRY = 'https://registry.npmjs.org/@fission-ai%2Fopenspec/latest'
RELEASES = 'https://github.com/Fission-AI/OpenSpec/releases'
EXCLUDE = ['openspec/changes/archive', 'tools/openspec-version.py']
PIN = re.compile(re.escape(PACKAGE) + r'@([0-9A-Za-z](?:[0-9A-Za-z.\-]*[0-9A-Za-z])?)')
# The package name after `/` is a URL path, such as the npm page of the package, not a command.
UNPINNED = re.compile(r'(?<!/)' + re.escape(PACKAGE) + r'(?![\w-])(?!@[0-9A-Za-z<])')
VERSION = re.compile(r'^\d+\.\d+\.\d+$')


def occurrences():
    """(file, line number, version) of every command in the files git does not ignore.

    A command without a version has the version None.
    """
    pathspecs = ['--', '.'] + [f':!{p}' for p in EXCLUDE]
    r = subprocess.run(['git', 'grep', '--untracked', '-z', '-n', '-I', '-F', PACKAGE] + pathspecs,
                       capture_output=True)
    if r.returncode not in (0, 1):
        stderr = r.stderr.decode('utf-8', 'replace')
        fail('git grep failed', stderr or f'git grep exited with {r.returncode}.\n')
    found = []
    # Bytes, so that a lone CR or bytes that are not UTF-8 do not change the lines.
    for line in filter(None, r.stdout.decode('utf-8', 'surrogateescape').split('\n')):
        path, number, text = line.split('\0', 2)
        for m in PIN.finditer(text):
            found.append((path, int(number), m.group(1)))
        for _ in UNPINNED.finditer(text):
            found.append((path, int(number), None))
    return found


def escape(data, prop=False):
    """Escapes data for a GitHub workflow command; prop=True for a property value."""
    data = data.replace('%', '%25').replace('\r', '%0D').replace('\n', '%0A')
    if prop:
        data = data.replace(':', '%3A').replace(',', '%2C')
    return data


def fail(title, text):
    print(f'ERROR: {title}\n\n{text}', file=sys.stderr)
    if os.environ.get('GITHUB_ACTIONS') == 'true':
        first = ' '.join(text.split('\n\n', 1)[0].split())
        print(f'::error title={escape(title, True)}::{escape(first)}')
        summary = os.environ.get('GITHUB_STEP_SUMMARY')
        if summary:
            with open(summary, 'a') as f:
                f.write(f'## {title}\n\n{text}\n')
    sys.exit(1)


def pinned_version(found):
    if not found:
        fail('OpenSpec version not found',
             f'No command in the repository names `{PACKAGE}@<version>`. The OpenSpec commands in\n'
             f'`openspec/README.md` are expected to name the pinned version.')
    unpinned = [(p, n) for p, n, v in found if v is None]
    if unpinned:
        lines = '\n'.join(f'- `{p}:{n}`' for p, n in unpinned)
        fail('OpenSpec command without a version',
             f'Every command must run the CLI as `npx {PACKAGE}@<version>`, so a new release changes\n'
             f'nothing until it is adopted on purpose. These name the package without a version:\n\n'
             f'{lines}\n\n'
             f'Add `@` and the version that the other commands name.\n')
    versions = sorted({v for _, _, v in found})
    bad = [(p, n, v) for p, n, v in found if not VERSION.match(v)]
    if len(versions) > 1 or bad:
        lines = '\n'.join(f'- `{p}:{n}` names `{v}`' for p, n, v in found)
        most = max(versions, key=lambda v: sum(1 for _, _, x in found if x == v))
        fail('OpenSpec version differs between commands',
             f'Every command must name the same OpenSpec version, as a number such as `2.3.0`, never\n'
             f'`latest`, so a new release changes nothing until it is adopted on purpose. Found:\n\n'
             f'{lines}\n\n'
             f'To fix it, set one version everywhere, for example the one most commands use:\n\n'
             f'    python3 tools/openspec-version.py --set {most if VERSION.match(most) else "<version>"}\n')
    return versions[0]


def as_tuple(version):
    # A pre-release such as 2.5.0-beta.1 counts as its base version.
    base = version.split('-', 1)[0]
    return tuple(int(x) for x in base.split('.'))


def check_latest(pinned):
    try:
        with urllib.request.urlopen(REGISTRY, timeout=30) as response:
            latest = json.load(response)['version']
        newer = as_tuple(latest) > as_tuple(pinned)
    except (OSError, KeyError, TypeError, ValueError) as e:
        fail('OpenSpec release lookup failed', f'Could not read the latest release from {REGISTRY}: {e}\n')
    if not newer:
        print(f'OpenSpec {pinned} is pinned and is the latest release.')
        return
    # --set takes only a plain version, so a pre-release gets a placeholder.
    step = latest if VERSION.match(latest) else '<version>'
    fail(f'OpenSpec {latest} is released, this repository uses {pinned}',
         f'A newer OpenSpec CLI is available. Nothing changes until it is adopted on purpose; to do so:\n\n'
         f'1. Read the release notes from {pinned} to {latest}: {RELEASES}\n'
         f'   Look for changes to the built-in `spec-driven` schema (its instructions and templates)\n'
         f'   and to `openspec validate`.\n'
         f'2. Bring the workflow schema copy in `openspec/schemas/spec-driven-with-adr/` up to date with\n'
         f'   the built-in schema of {latest}: follow all steps in `openspec/README.md`, "Updating the\n'
         f'   workflow schema to a new OpenSpec release".\n'
         f'3. Change the version in every command:\n\n'
         f'       python3 tools/openspec-version.py --set {step}\n\n'
         f'4. Check the result: `python3 tools/openspec-version.py`, then with the new version\n'
         f'   `npx {PACKAGE}@{latest} schema validate spec-driven-with-adr`,\n'
         f'   `validate --changes --strict` and `validate --specs --strict`.\n'
         f'5. Regenerate your local skills with\n'
         f'   `npx {PACKAGE}@{latest} init --tools <tool> --scope project`\n'
         f'   and open a pull request with the changes.\n\n'
         f'This check runs once a week and fails until the release is adopted.\n')


def set_version(version):
    if not VERSION.match(version):
        sys.exit(f'Not a version number: {version}')
    changed = set()
    for path, _, old in occurrences():
        if old is None or old == version or path in changed:
            continue
        with open(path, encoding='utf-8', newline='') as f:
            text = f.read()
        with open(path, 'w', encoding='utf-8', newline='') as f:
            f.write(PIN.sub(f'{PACKAGE}@{version}', text))
        changed.add(path)
    for path in sorted(changed):
        print(f'{path}: {PACKAGE}@{version}')
    if not changed:
        print(f'Every command already names {version}.')


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--latest', action='store_true', help='also compare with the latest release on npm')
    parser.add_argument('--set', metavar='VERSION', help='change the version in every command')
    args = parser.parse_args()
    os.chdir(subprocess.run(['git', 'rev-parse', '--show-toplevel'], capture_output=True, text=True,
                            check=True).stdout.strip())
    if args.set:
        set_version(args.set)
        return
    pinned = pinned_version(occurrences())
    print(f'Every command names OpenSpec {pinned}.', flush=True)
    if args.latest:
        check_latest(pinned)


if __name__ == '__main__':
    main()
