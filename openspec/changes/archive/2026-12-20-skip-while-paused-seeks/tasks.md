# Tasks

## 1. Seek for a skip while paused

- [x] 1.1 Bump `ratv` and `ratv-hap` in `Cargo.toml`, and `ratv` in `tools/remote-sim/Cargo.toml`, to `863bc2b`, which adds `ClientOptions::seek_skips_while_paused`; keep the default in `src/device/actor/connect.rs`
- [x] 1.2 Turn the option off for the remote-sim second connection (`tools/remote-sim/src/oracle.rs`)
- [x] 1.3 Map the ratv MRP size error (`Argument::MessageSize`) to the too-large text in `src/errors.rs`; verify with `too_large_text`
- [x] 1.4 Add the remote-sim step `skip_ways` with its `driver skip` rounds (`tools/remote-sim/src/checks.rs`, `main.rs`, `oracle.rs`, README)
- [x] 1.5 Run `skip_ways` against a real Apple TV with the Apple TV app

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Add the `CHANGELOG.md` entry: "Skip forward and skip back work while a video is paused. Some apps, such as the Apple TV app, ignored them after a pause.", and the entry for the Screensaver fix of the ratv bump
- [x] 2.2 Write ADR `docs/adr/0017-a-skip-while-paused-is-a-seek.md`
- [x] 2.3 Write the `media-player` delta and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`

## Workflow follow-up

- Archived after commit `80a6b09` on `main`; no pull request implements it.
