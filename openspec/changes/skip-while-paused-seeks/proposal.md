# Proposal

## Why

In the Apple TV app on tvOS 27.2.1, the first skip after a pause from playing does nothing. The
Apple TV answers the skip, but the position does not move. This holds for the MRP skip, the
Companion skip and the Right key. Skips that follow less than about 4 s apart show no new
position while paused, so a held skip button and fast taps seem to do nothing; at play, the video
jumps by all of them. A seek always works as the first command and ends
the lock. Users pause, press skip, and nothing happens.

## What Changes

- The driver moves to a ratv version whose `AppleTv::skip` seeks while paused
  (`ClientOptions::seek_skips_while_paused`, on by default). The driver keeps the default.
- While the item is paused, `SKIP_FORWARD` and `SKIP_BACKWARD` then move the position by the skip
  interval of the app with a seek, if the position is known, MRP is open and the app lists the
  seek command. A seek while paused, for example from the seek bar, counts too: a skip right after
  it builds on its target.
  Skips that follow fast build on the last target, so a held skip and fast taps move on.
- While playing, in apps that ratv keeps on the skip (for example Disney+), or without a known
  position, MRP or seek command, the skip is sent as before.
- The remote-sim second connection turns the option off, so its probes send real skips.
- The same ratv bump reports an MRP message over the size limit as an invalid argument. The
  driver maps it to the same too-large text as the Companion error. The bump also fixes the
  Screensaver command, which waited for a timeout and could drop the connection; `CHANGELOG.md`
  says so.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `media-player`: a skip while paused moves the position.

## Impact

- Integration API messages: `entity_command` of the media player with `SKIP_FORWARD` and
  `SKIP_BACKWARD`, and the same commands of the remote entity, also held.
- Apple TV protocols: MRP `SeekToPlaybackPosition` while paused; MRP `SkipForward` /
  `SkipBackward` or Companion `SkipBy` otherwise. ratv picks the command.
- Measured on tvOS 27.2.1 with the Apple TV app.
- Code: the ratv and ratv-hap revision in `Cargo.toml` and the ratv revision in
  `tools/remote-sim/Cargo.toml`, a comment in `src/device/commands.rs`, the error mapping in
  `src/errors.rs`, `tools/remote-sim`, `CHANGELOG.md`, `docs/ARCHITECTURE.md`.
- No work needed in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
