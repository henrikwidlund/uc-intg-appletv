# Tasks

## 1. Result of a close during the start of Siri

- [x] 1.1 In `src/device/actor/siri.rs`, return `SiriRun::StartClosed` when the start of Siri fails with an error that `ratv::Error::is_closed` accepts, and map it in `siri_result` to `SERVICE_UNAVAILABLE` with `SIRI_CLOSED` and the warning `[<name>] Siri failed: <error>`; verify with `siri_start_close_is_unavailable`
- [x] 1.2 Keep `NotConnected`, the pairing text after an authentication error, and a close after the start; verify with `siri_start_close_is_unavailable`, `siri_without_connection_is_unavailable` and `siri_text_after_auth_error`
- [x] 1.3 Name the close while Siri starts next to `SIRI_CLOSED` in `docs/ARCHITECTURE.md`
- [x] 1.4 No remote-sim change: it reads `Siri failed` as a failure and no Siri error code

## 2. Records

- [x] 2.1 Add the `CHANGELOG.md` entry: "A Siri press while the connection to the Apple TV closes as Siri starts shows the same error as a close before Siri starts."
- [x] 2.2 Write the `siri-voice` delta and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`

## Workflow follow-up

- Archived after commit `3bd7b7a` on `main`; no pull request implements it.
