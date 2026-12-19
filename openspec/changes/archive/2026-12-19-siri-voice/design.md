# Design

## Context

Current State Analysis, measured at commit `3ba1d3e` (`main`). See proposal.md for the why.

- Entity: `siri_audio` (`src/entities/voice.rs:18`, 1 channel, `VOICE_SAMPLE_RATE` 16000 at
  `:15`, `I16`), `entity` without features (`:27`), `state` (`:34`). The device manager adds it
  with the handler `SiriVoice` (`src/driver/manager.rs:831`). `Snapshot::siri` is set from
  `siri_available` at the connect (`src/device/actor/connect.rs:285`), at a lost protocol
  (`:474`), at a failed MRP join (`:858`) and at a new Siri mode (`src/device/actor/mod.rs:899`).
- Voice handler (`src/driver/voice.rs`): `relay` (`:39`) checks the format (`check_audio`,
  `:209`), sends `VoiceStart` with a token unique in the driver (`src/device/mod.rs:156`),
  waits for `SiriEvent::Ready`, calls `ready()`, and puts each chunk in the audio queue of the
  session (`queue_chunk`, `:122`), skipping empty chunks (`:83`). It logs the chunk count, bytes
  and seconds at the end of the audio (`:102`). `SiriGuard` (`:165`) sends `VoiceAbort` on drop
  unless the end event came (`:181`). `start_error` (`:220`) maps a refused start.
- Actor (`src/device/actor/siri.rs`): bounds `SIRI_AUDIO_TIMEOUT` 10 s (`:22`), `SIRI_QUEUE`
  256 (`:25`), `SIRI_WAIT` 15 s (`:27`), text `SIRI_CLOSED` (`:31`). `voice_start` (`:185`)
  starts a connect, checks `siri_available` when no connect runs (`:203`), replaces the session
  (`new_siri_session`, `:168`), waits for the connect with `JoinWait::Full` in MRP mode and
  `JoinWait::Deadline` in Auto (`:243`), waits for `siri_lock` (`:228`), starts Siri
  (`start_siri`, `:369`), sends `Ready` with a queue of 256 (`:238`), and relays the audio
  (`relay_audio`, `:296`). `siri_result` (`:382`) gives the Remote error. `voice_abort` (`:443`)
  finds the current session or one whose future still runs (`siri_running`).
- Siri mode: `SiriMode` (`src/config_store.rs:399`), Auto by default, labels at `:408`.
- Library at `a27ce7a`: audio queue of 64 chunks per session, a time limit from `voice_start`
  (30 s when not given), handler dropped 5 s after an abort, one session per voice entity,
  503 for `voice_start` from another Remote while a session runs.
- Tests at `3ba1d3e`: 19 tests (0 property tests) in `src/device/actor/siri.rs`,
  11 tests (0 property tests) in `src/driver/voice.rs`, 1 test (0 property tests) in
  `src/entities/voice.rs`.
  remote-sim steps: `siri_wake`, `siri_direct`, `siri_cases`.

## Goals / Non-Goals

**Goals:**

- Record the voice session as it is, with every bound and error text.

**Non-Goals:**

- The setup page field of the Siri mode (capability `setup-flow`).
- The connect and the MRP join (capability `device-connection`).
- Speech or text back to the Remote: Siri answers on the TV.

## Decisions

### The actor owns Siri; the handler owns the Remote side

The handler runs on a task of the library and talks to the Remote session. The actor holds the
ratv handle and runs Siri as a future. They talk through `VoiceStart`, `VoiceAbort`, an event
channel per session (`Ready`, `End`) and the audio queue. Each session sends at most two
events, so the event channel needs no bound. The drop guard makes sure that each way out of the
handler ends Siri on the TV.

### Ready only after the Siri start

The Remote starts to record after `ready`. The actor sends `Ready` when the ratv Siri start has
returned: the Apple TV took the start. Over MRP, ratv keeps the audio until the Apple TV records.
Sent earlier, the audio would only fill the library queue of 64 chunks while Siri starts, and the
session would end with an error.

### No chunk is dropped

A missing chunk cuts words. So the handler waits while the 256 places are full; back pressure
then fills the library queue, which ends the session when it is full. Alternative: drop old
chunks. Rejected: Siri would hear broken speech.

### Siri over Companion

See ADR 0013.

### Bounds

| Bound | Value | When exceeded |
|---|---|---|
| Audio chunks that wait for Siri (driver) | 256 | the handler waits |
| Audio chunks that wait for the handler (library) | 64 | the library ends the session with an error |
| Wait for the Siri session before | 15 s | `UNEXPECTED_ERROR` |
| Time without audio | 10 s | Siri ends |
| Wait for the connect, and in MRP mode for the MRP join | 10 s | Siri starts without it, or fails |
| Wait for MRP in Auto mode | 0.5 s after the connect | Siri starts over Companion |
| Session time limit (library) | from `voice_start`, 30 s by default | `TIMEOUT`; the guard ends Siri |
| Handler after an abort (library) | 5 s | dropped; the guard ends Siri |

## Risks / Trade-offs

Failure Mode Analysis (voice audio streaming, connection, actor lifecycle):

- [The Remote disconnects during a session] → the library aborts the session; the guard sends
  `VoiceAbort`; the actor ends Siri and drops the queued audio.
- [The handler is dropped at the session time limit] → the guard sends `VoiceAbort`.
- [A new session of the same Remote starts while the old one still sends audio] → the library
  aborts the old one; from the moment the abort arrives, its audio that still waits is dropped;
  the new one waits up to 15 s for the old Siri to end.
- [A disconnect or a new configuration during the wait for the connect] → Siri does not start;
  the error is `SIRI_CLOSED`, `The connection to the Apple TV closed before Siri started.`
- [The connect fails] → Siri does not start; the error is `Apple TV is not connected` or the
  pairing text.
- [The device actor stops during a session] → its futures are dropped; the event channel
  closes; the handler ends the session with `The Apple TV is not available.`
- [Siri is off on the Apple TV] → `SERVICE_UNAVAILABLE` with the settings path.
- [MRP Siri on tvOS 27.2 and 27.2.1 does not hear the audio] → Auto is the default; MRP only is
  labeled for finding errors.
- [The Remote sends no audio] → `no audio from the Remote`, unless the session was replaced
  or aborted.

## Migration Plan

Nothing to migrate: the behavior exists at `3ba1d3e`. Verification target: the unit tests
listed above, and the remote-sim steps `siri_wake`, `siri_direct` and `siri_cases` against a
real Apple TV with default features, in the Siri mode Auto.

## Open Questions

None.
