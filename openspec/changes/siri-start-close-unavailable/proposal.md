# Proposal

## Why

When the connection to the Apple TV closes while a Siri session waits for the connect, the Remote
gets `SERVICE_UNAVAILABLE` with a clear text. When the same close comes a moment later, while ratv
starts Siri, the Remote got `UNEXPECTED_ERROR` with the raw error text. The user sees two different
errors for the same cause. Both should give the same result.

## What Changes

- A close of the connection while Siri starts ends the session with `SERVICE_UNAVAILABLE` and
  `The connection to the Apple TV closed before Siri started.`, the same as a close before the
  start.
- The log keeps the warning `[<name>] Siri failed: <error>` for it.
- A close after Siri has started is not changed: it stays `UNEXPECTED_ERROR` with the text of the
  error.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `siri-voice`: a close during the start of Siri gives `SERVICE_UNAVAILABLE` and the text of a
  close before the start.

## Impact

- Integration API messages: `assistant_event` of type `error` with the error code
  `SERVICE_UNAVAILABLE`, at the end of a voice session started by `entity_command`
  `voice_start`.
- Apple TV protocols: the start of Siri over Companion or MRP through ratv. A closed connection
  comes back as `ratv::Error::Closed` or `ratv::Error::Disconnected` (`ratv::Error::is_closed`).
- No tvOS version dependency.
- Code: `src/device/actor/siri.rs` and its tests, `docs/ARCHITECTURE.md`, `CHANGELOG.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
