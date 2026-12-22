# Proposal

## Why

The driver leaves out a position pair (position and its time) that the Remote already has. Today
it does so only when the playback state and the length are the same as sent before. When the state
or the length changed, it sends the pair again, also when the pair is identical to the sent one:
the same position and the same time. That send gives the Remote nothing: it keeps counting from the
same values. The Denon AVR driver of the same maintainer never sends an identical pair again.

## What Changes

- A position pair with the position and the time of the sent pair is never sent again, also when
  the playback state or the length changed. The new state and the new length are still sent.
- Everything else stays: a pair with another position or time is sent with a new state or length,
  the pair is forgotten when a Remote leaves standby, when the device connects and when the media
  is cleared, and no pair gets a new time from the driver.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `media-position`: a pair that is equal to the sent pair is left out, also with a new state or
  length.

## Impact

- Integration API messages: `entity_change` of the media player, attributes `media_position` and
  `media_position_updated_at`.
- Apple TV protocols: none. The driver reads the same MRP values.
- No tvOS version dependency.
- Code: `src/driver/position.rs` and its tests, `docs/ARCHITECTURE.md`, `CHANGELOG.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
