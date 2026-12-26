# Proposal

## Why

The voice button and a held button can fail when the Remote wakes while the driver connects. The
voice session, or the begin of the held button, waits for the connect. When a Remote asks for the
device during that connect (for example, the link reports that the Remote left standby after the
press came) and the connect fails, the driver connects again at once. A waiting command goes on
with that next connect, as designed, but the close between the two connects has already let go of
the voice session and of the hold:

- Voice: Siri starts and ends at once. On an awake Apple TV, Siri flashes on the TV and the Remote
  shows `No audio from the Remote`; on a sleeping Apple TV, the driver sends no wake and the Remote
  shows `The connection to the Apple TV closed before Siri started`, while the connection is up.
- Held button (press-and-hold on): the begin is dropped with
  `not sent: the connection closed after the hold of the button`. A held volume button does
  nothing, a held NEXT button starts no fast forward, and a held key does not go down.

The voice case on an awake Apple TV and the hold case are in the last release (`v0.0.4-pre05`).
The sleeping case is in code that is not released yet. No test covers these cases, and no device
run has shown them: they need a connect that fails at the right moment.

## What Changes

- A close of the connection keeps a voice session that still waits for the connect. When the
  driver connects again at once, the session starts Siri on that connect and gets its audio.
- The close at a failed connect that the driver retries at once keeps the hold whose begin waits
  for the connect. Its begin is sent on the next connect, and its release ends it, as for any
  kept hold.
- Both still end as before at a requested disconnect, at a new configuration, at a pairing error,
  when the next connect fails, and when the device stops. The voice session also ends at an abort
  and at a new session; the hold also ends at its release and at the next hold.
- The waits keep their limits: 10 s from the start of the session, and 10 s from the hold for its
  begin, as for a command.
- A voice session that has started Siri, or waits after the connect, ends at a close as before. A
  hold whose run has started ends at a close as before.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `siri-voice`: a voice session that waits for a connect also waits for the next connect that the
  driver starts at once after that connect failed (an ADDED requirement), and for a new connect
  that a press, or a Remote that asks for the device, starts right after a failed connect. It also
  says that only the last connect counts, and that the failed connect does not end the session.
  No existing requirement changes.
- `press-and-hold`: MODIFIED "A hold begin is not sent after a close": a connect that the driver
  retries at once is no such close, and the begin is sent after the next connect. Its scenarios
  for this case are added to that requirement. "Every exit ends a kept hold" is not changed: its
  text, as the open change `release-with-wake-keeps-commands` sets it, has 496 of 500 characters
  (design.md, Open Questions, answered: it stays as it is).

## Impact

- Integration API messages: `voice_start` and the voice session events (`ready`, the end event
  with its error); `entity_command` with the press-and-hold commands of the remote entity and the
  media player. The device side gets `exit_standby` or `connect` from the Remote during the
  connect. No new message, no change on the wire.
- Apple TV protocols: none change. Companion (`start_siri`, the wake key, the power state, keys)
  and MRP calls are the same.
- No tvOS version dependency.
- Code: `src/device/actor/siri.rs` (the session state and its tests), `src/device/actor/mod.rs`
  (`close`, `close_for` and the enum `CloseKind`), `src/device/actor/connect.rs`
  (`connect_failed`, `lost_connection_for` and docs), `src/device/actor/holds.rs` (a new exit of a
  hold, docs and tests), `src/device/actor/run.rs` (docs and tests),
  `src/device/actor/tests.rs` (the test helper `end_connect` moves there). Docs:
  `docs/ARCHITECTURE.md`, sections "Siri voice" and the holds of the command queue.
  `CHANGELOG.md`: one line under `### Fixed`.
- No work in ratv or in `ucr-integration`. No new dependencies.
- Order: this change is archived after the open changes `ratv-siri-asleep-and-endpoint`, whose
  wake of a sleeping Apple TV one scenario needs, and `release-with-wake-keeps-commands`, which
  modifies "Every exit ends a kept hold" in the same spec.
