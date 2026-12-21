# ADR 0010 — The Remote build is a static musl binary

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-19                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | change `build-and-diagnostics`, `f0e1265`, `.github/workflows/build.yml`, capability `packaging-and-release` |

## Context

The Remote runs the driver from an install archive on aarch64 Linux. A binary that links the C
library of the firmware depends on the version of that library on the Remote, and its build
needs the toolchain of the firmware.

Commit `f0e1265` gives the reason for the change: the Remote build cross-compiled for
`aarch64-unknown-linux-gnu` with the Buildroot toolchain of the Remote, a 411 MB download with a
relocate script and a linker wrapper. Its linker setting also needed a workaround in every
arm64 Linux build.

## Decision

**The Remote binary is a static `aarch64-unknown-linux-musl` binary, built natively on an arm64
runner.** It does not depend on the C library of the firmware and needs no toolchain download.

**The CPU flags of the Remote (`-C target-cpu=cortex-a55`) are set only in the job that builds
the Remote archive.** The Linux arm64 binary for computers is built without them, so it runs on
older arm64 CPUs too.

The Linux binaries for computers are static musl binaries as well, so they run on any
distribution.

Alternatives considered:

- **A gnu cross build with the Buildroot toolchain of the Remote.** The approach until
  `f0e1265`. Rejected: the large download, the extra scripts, and the linker workaround in
  every arm64 Linux build.
- **One arm64 build for the Remote and for computers.** Rejected: the Remote CPU flags would stop
  the binary on older arm64 CPUs (the comment at `RUSTFLAGS` of the job `Remote build` in
  `.github/workflows/build.yml` says so), and without them the Remote would lose the optimizations
  for its CPU. The maintainer (2026-12-18): "i would argue that UC should target the processor they
  use on the remote, not remove free optimizations".

## Consequences

**Positive**

- A firmware update of the Remote cannot break the binary through its C library.
- The build has no toolchain download and no linker wrapper.
- The same target is tested in CI (`aarch64-unknown-linux-musl` on an arm64 runner).

**Negative / costs**

- Two arm64 Linux builds: one with the Remote CPU flags, one without.
- A crate with C code must build for musl.
