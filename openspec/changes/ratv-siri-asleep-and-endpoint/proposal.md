# Proposal

## Why

The driver moves its ratv pin from `2720a0a` to `a99f1fc`. At the new pin, Siri over Companion
follows the iPhone remote (ratv ADR 0044), and three things that the driver relies on changed:

- A Siri start on a sleeping Apple TV fails with the new `Error::SiriAsleep`. The driver has no
  handling for it, so the user gets `UNEXPECTED_ERROR` with a raw error text, and Siri does not
  start.
- ratv no longer ends the Siri session when the Apple TV stops listening. Without a change, the
  driver holds Siri until the Remote stops the audio, longer than with the old pin. On tvOS
  27.2.1 a Siri that is held past the end of listening can leave a dimmed layer on the TV that
  blocks navigation for minutes. The change keeps the short hold of the old pin. It is not known
  whether the short hold prevents the layer: ratv saw the layer also without a release.
- The start of Siri no longer waits for the answer of the Apple TV. A failed start shows in a
  later audio call or at the end of the session. A connection that closes right after the start
  then gives `UNEXPECTED_ERROR` where it gives a clear text today.

The pin bump and these three fixes belong in one change: the bump alone makes Siri worse.

## What Changes

- The ratv and ratv-hap pin moves to `a99f1fcde743fcee047cebd23150b1b759650715`, in the driver and
  in tools/remote-sim.
- Siri on a sleeping Apple TV: the driver wakes the Apple TV, waits until it is awake (at most
  15 s for both), and starts Siri again in the same voice session, one time. The Remote gets
  `ready` only after that start. When the Apple TV does not wake in time, the session ends with
  `SERVICE_UNAVAILABLE` and the text `Apple TV did not wake up in time for Siri`.
- When the Apple TV tells over Companion that it stopped listening, the driver sends no more
  audio, ends Siri and ends the voice session with `finished`. The session ends at the same
  moment as with the old pin, where ratv ended it. One difference stays: the old pin sent no
  release after the signal, and the new pin sends the Siri key up and `_siriStop`. A signal that
  comes before the first audio of the session is ignored. Siri over MRP has no such signal and
  is not changed.
- A connection that closes before any audio of the session was sent to Siri gives
  `SERVICE_UNAVAILABLE` and `The connection to the Apple TV closed before Siri started`, also when
  ratv reports the close in the first audio call or at the end of a session without audio.
  Other errors of the start, and a close after audio was sent, stay `UNEXPECTED_ERROR` with the
  text of the error.
- The Remote gets `ready` when the Siri start was sent. Over Companion the driver does not wait
  for the answer of the Apple TV to the start.
- tools/remote-sim: `ask_siri` reports "Siri had started" only when audio was sent, a new
  check asks Siri while the Apple TV sleeps, and case 3 of `siri_cases` reports how much audio
  its second session sent.
- No change of the connect code. The connect sends one more optional request
  (`FetchSiriStatus`); the tasks measure the connect time before and after the bump.

No breaking change for users: `config.json`, backups, entity ids and command names stay.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `siri-voice`: five changed requirements (when the Remote gets `ready`, that no audio is
  dropped, when Siri ends, the error for a close at the start, the text for a close at the
  start) and three new ones ("Siri wakes a sleeping Apple TV", "A session that ends during the
  wake does not start Siri", "A session ends when the Apple TV stops listening").

## Impact

- Integration API messages: `entity_command` `voice_start`, the binary voice messages, and
  `assistant_event` of the types `ready`, `finished` and `error` (error codes
  `SERVICE_UNAVAILABLE` and `UNEXPECTED_ERROR`). No message changes.
- Apple TV protocol messages (Companion, sent and read by ratv): `_hidC` (the Siri key and the
  Wake key), `_siriStart`, `_siA`, `_siriStop`, the request `_siriEndpoint` of the Apple TV, the
  power state event (`SystemStatus`) and `FetchSiriStatus` at the connect. MRP: no change.
- tvOS versions: ratv tested Siri over Companion at the new pin on tvOS 27.3. On tvOS 27.2.1 a
  Siri that is held past the end of listening can leave a dimmed layer on the TV. tvOS 27.3 also
  sends a late `_siriEndpoint` right after a normal release. On tvOS 26 the Apple TV stops
  listening only after the release, so no signal comes during the audio.
- Code: `Cargo.toml`, `Cargo.lock`, `tools/remote-sim/Cargo.toml`, `tools/remote-sim/Cargo.lock`,
  `src/device/actor/siri.rs`, `src/device/actor/mod.rs`, `src/device/actor/playing.rs`,
  `src/device/actor/connect.rs`, `tools/remote-sim/src/oracle.rs`,
  `tools/remote-sim/src/checks.rs`, `tools/remote-sim/src/main.rs` (the step list, for the new
  check), `tools/remote-sim/README.md`, `tools/manual_test.sh` (one step for the real Remote),
  `docs/ARCHITECTURE.md`, `CHANGELOG.md`.
- ratv: no work needed. The change uses ratv as it is at `a99f1fc` (ratv change
  `openspec/changes/archive/2026-12-24-siri-hold-as-iphone-remote` and ratv ADR 0044 at that
  commit; no open issue or pull request).
- The UC Rust integration library (`ucr-integration`): no work needed.
- No new dependencies.
