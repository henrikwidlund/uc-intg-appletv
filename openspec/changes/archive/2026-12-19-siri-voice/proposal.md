# Proposal

## Why

Siri is the only way to search and ask on the Apple TV from the Remote. A voice session involves
the Remote, the library and the Apple TV, and it must always end Siri on the TV, also when the
Remote goes away. Its rules were only written in the code, the README and the
architecture notes. This change records them as a spec, as part of the OpenSpec backfill
(ADR 0001), measured at `3ba1d3e`.

## What Changes

- Records the voice assistant entity, its audio format and its state.
- Records the session: the ready event after the Siri start, the queues (64 in the library, 256
  in the driver) and that no audio is dropped, the 15 s wait for the session before, the 10 s
  audio timeout, the abort guard, one session per entity, and the error codes and texts.
- Records the Siri mode of each Apple TV: Auto (Companion, else MRP) and MRP only.
- No code changes. This is a backfill of behavior that exists.

## Capabilities

### New Capabilities

- `siri-voice`: the voice assistant entity and the Siri voice session from the voice button to
  the end of Siri on the Apple TV.

### Modified Capabilities

None.

## Impact

- Integration API messages: the `voice_start` command of a `voice_assistant` entity and its
  `result`, the binary audio messages (`VoiceData`, `VoiceEnd`), and the assistant events
  `ready`, `finished` and `error` with the codes `SERVICE_UNAVAILABLE`, `INVALID_AUDIO`,
  `TIMEOUT` and `UNEXPECTED_ERROR`.
- Apple TV protocol messages, as ratv sends them: the Companion Siri start, audio and stop, and
  the Siri endpoint event; over MRP the voice input device and `SendVoiceInputMessage`.
- MRP Siri audio is not heard on tvOS 27.2 and 27.2.1, and is heard on tvOS 26.6.1 and 27.3
  (ADR 0013).
- No new dependencies. ratv is used with its feature `opus`. No work in ratv or
  `ucr-integration` is needed.
- Code: `src/driver/voice.rs`, `src/device/actor/siri.rs`, `src/entities/voice.rs`,
  `src/config_store.rs` (`SiriMode`).
