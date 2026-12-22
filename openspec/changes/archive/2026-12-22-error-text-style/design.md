# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/device/mod.rs:54`: `DEVICE_STOPPED` is `The Apple TV is not available.`
- `src/device/actor/siri.rs`: `SIRI_CLOSED` (`:31`) is
  `The connection to the Apple TV closed before Siri started.`; `siri_result` gives
  `no audio from the Remote` (`:421`), `Siri is off on the Apple TV: Settings > General > Siri.`
  (`:428`) and `Apple TV did not start listening. Check that Siri is on: Settings > General > Siri.`
  (`:435-436`).
- `src/entities/mod.rs:28-30`: `not_supported` gives the bare command id as the text of a 501
  answer. It is used for the hold, the release and the stop of a remote entity without
  press-and-hold (`src/entities/remote.rs:297`) and for the hold and the release of the media
  player.
- The other texts of the driver follow the rule already: 17 texts in `src/errors.rs`,
  `src/device/commands.rs`, `src/entities/`, `src/device/actor/` and `src/driver/voice.rs` were
  checked.
- Texts that come from a library and stay: `missing parameter: <name>` (`ucr-integration`) and
  the texts of ratv errors. The library text `unknown command: stop_send` for the name `stop_send`
  in `send_cmd` (`src/entities/media_player.rs:549`) is not part of this change: the name is
  answered OK (change `no-device-command-answers-ok`), so the Remote gets no text for it.
- tools/remote-sim and `tools/manual_test.sh` read none of the changed texts in full:
  `manual_test.sh:574` names `Siri is off on the Apple TV`, which the new text still has.

## Goals / Non-Goals

**Goals:**

- One style for the error texts of the driver, written down where the texts are made.
- A 501 answer for a command id says `Unknown command: ` and the id.

**Non-Goals:**

- Texts of a library that the driver passes on.
- Texts of the setup pages and of setup errors: they are full sentences on a page.
- Log lines.

## Decisions

- **The rule is one doc sentence on `ServiceError`**, as in the Denon AVR driver. Alternative: a
  test over all texts. Rejected: the texts are made in many places, also with `format!`, so a test
  cannot find them all.
- **`not_supported` writes `Unknown command: <id>` without quotes.** The id is a command id of the
  library, not text from the Remote, so it needs no quotes and no cut. An unknown name from the
  Remote keeps its quotes: `Unknown command: "jump"`.
- **The text of a Siri that does not listen is one sentence**, so that it needs no period:
  `Apple TV did not start listening, check that Siri is on: Settings > General > Siri`.

## Risks / Trade-offs

- [A user or a tool that matches an old text does not find it] → The texts are for people. The
  CHANGELOG names the change.

## Migration Plan

- Bounds: none new.
- Verification: unit tests, default features: `device_stopped_error` (`src/errors.rs`),
  `siri_without_audio_is_an_error` and `siri_not_started_is_an_error_only_when_closed`
  (`src/device/actor/siri.rs`), `parse_does_not_support_press_and_hold` (`src/entities/remote.rs`),
  `without_press_and_hold_a_held_button_is_a_tap` (`src/driver/handlers.rs`). No remote-sim test:
  remote-sim reads none of the texts.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
