# Design

## Context

Current State Analysis, measured at commit `3ba1d3e` (`main`):

- `src/setup/mod.rs` (751 lines, tests in `src/setup/tests.rs`: 51 tests (2 property tests))
  gives the flow of the UC Rust integration library (`ucr-integration`) the Apple TV steps.
  - `Network` (`:57-90`) is the trait that tests replace: `scan`, `find`, `pair`, `pair_time_limit`
    (`PAIR_TIME_LIMIT` = 30 s, `:53`) and `finish`. `Ratv` (`:94-125`) implements it.
  - `Found` (`:129-157`) and `stored_address` (`:174-178`): the address to store of a found
    Apple TV.
  - `device_address` (`:213-234`) with `Seen` (`:182-199`) and `AddressField` (`:238-255`) is
    the one rule for an entered address.
  - `apply_options` (`:259-264`), `configure` (`:272-295`), `device_page` (`:389-395`): the
    options of the device and options pages.
  - `merged` (`:310-331`) is the merge hook; `matching_config` (`:335-349`) and
    `paired_config` (`:355-386`) keep a configured device in a new pairing.
  - `checked` (`:398-408`) refuses a device that fails `DeviceConfig::check`.
  - `parse_address` (`:432-437`), `pin_error` (`:452-460`), `ask_until_valid` (`:469-483`).
  - `error_texts` (`:492-504`) and `setup_error` (`:507-522`): kind and text of each failure.
  - `AppleTvSetup::pair_with` (`:561-590`): the page `Connecting to <name>`, the time limit, the
    PIN page. `pair_again` (`:593-613`), `configure_device` (`:616-641`).
  - `impl DeviceSetup` (`:644-748`): `discover` (`:652-677`), `pair` (`:681-689`),
    `settings_form` (`:693-695`), `attention` (`:715-717`), `menu_actions` (`:719-724`),
    `action` (`:726-737`), `merge` (`:740-747`).
- `src/setup/pages.rs` (96 lines): the PIN page (`:13-16`), the device page (`:20-22`), the
  options page (`:28-45`) with its fields (`:50-90`), and `device_label` (`:93-96`).
- `src/device/discovery.rs` (5 tests (0 property tests)): `SCAN_TIMEOUT` = 3 s (`:14`),
  `UNICAST_TIMEOUT` = 2 s (`:16`), `scan_apple_tvs` (`:22-42`), `scan_address` (`:46-54`),
  `find` (`:60-83`), `has_endpoints` (`:86-89`), `pick_address` (`:140-145`). The model filter is
  `Device::is_apple_tv` of ratv (`ratv-discovery` `collector.rs:215-222`: model `AppleTV<n>,<m>`
  with n of 5 or more).
- `src/driver/lost_pairing.rs` (2 tests (0 property tests)): `LostPairings` (`:18-45`) and
  `PairingMark` (`:49-69`). The link sets the mark from each status (`src/driver/link.rs:211`);
  the manager removes it with the device (`src/driver/manager.rs:625`) and after a panic (`:696`).
- `resources/driver.json`: the intro page with `info` and `uc.expert`.
- `locales/en_US.json`: own English texts for library keys (address, backup, choice, two
  errors, menu, restore).
- `src/main.rs:96-99`: `apple_tv_flow` with the log level page of the library.

The library (`ucr-integration` at `a27ce7a`, `setup/devices/runner.rs`) shows the menu, the
advanced page, the address page, the `No device found` and `No new device found` pages, the
choice, the device page, backup, restore and the log level page; leaves out found devices that
are configured when a device is added; checks the restore (JSON list, no id twice, no empty id);
and aborts the setup.

## Goals / Non-Goals

**Goals:**

- Every failure ends the setup with a kind and a text the user can act on.
- A user can always fix a device without losing its entity ids: configure, pair again, or a
  first setup that pairs the same Apple TV.
- Nothing is stored before the last page.

**Non-Goals:**

- Translations of the Apple TV pages: they are English only; the common pages come translated
  from the library.
- How a stored change reaches the running device (see `device-store` and `device-connection`).

## Decisions

### The library flow with own actions

The setup runs on `DeviceSetupFlow` of the library; the driver adds only the Apple TV steps and
two own actions. See ADR 0009.

### One rule for an entered address

The address of a device can change on every setup path (pairing, device page, options page,
pair again, address page). `device_address` is the only place that decides it, so the paths
cannot disagree. An entered address wins only while it is shown in a field or while the Apple
TV still has it; a link to another Apple TV always ends it, because the entered address belongs
to the old Apple TV.

### Progress page and time limit for the pairing start

Commit `32ab4e8`: the setup showed no page while the driver connected to start the pairing, so
the Remote seemed to hang. The page `Connecting to <name>` is shown until the PIN is asked. The
30 s limit is longer than the about 15 s that ratv takes at most with its default step limits of
5 s, so it only ends a start that ratv does not end.

### PIN check before the send

Commit `f884d48`: ratv refuses a PIN with a non-digit and uses up the pairing prompt. The driver
checks it first and asks again, so the user does not need a new pairing.

### A text with each setup error

Commit `8c85050`: a failed setup sent only an error kind, so the user did not learn what went
wrong. Each failure sends a short text with its kind.

### Mark only a rejected pairing key

A device is marked `Pair again` only when its Apple TV rejected the pairing key. Another device
at the address gives the same connection status but is not marked: pairing again may be the
wrong fix there (`d4bc42d`, "Mark an Apple TV that must be paired again").

## Risks / Trade-offs

Failure Mode Analysis (pairing and the stored keys, files written to the config folder):

- [The Apple TV does not answer at the pairing start] → page `Connecting to <name>`; 30 s limit;
  `TIMEOUT`.
- [The user types a wrong character in the PIN] → checked before the send; the page is shown
  again; the prompt stays valid.
- [The Remote aborts during a scan or pairing] → the library drops the future; nothing is
  stored.
- [The running driver stores a found value during a setup page] → `merged` keeps it where the
  setup did not change it.
- [A pairing gives a device that cannot be read again] → `checked` refuses it; `OTHER` with
  the library text for a configuration that cannot be stored.
- [A restore pastes keys of another identifier] → the read of the device fails; the page is
  shown again.
- [The backup text reaches the log] → the driver never logs it; message tracing of the library
  shows `***`.

Bounds: search 3 s; unicast ask of a known address 2 s; pairing start 30 s; setup time
`UC_SETUP_TIMEOUT` (no limit by default). When a bound is passed, the search returns what it
found, a known address falls back to the multicast scan, and the pairing start and the setup
end with an error.

## Migration Plan

Nothing to migrate: this change records the behavior at `3ba1d3e`. Verification target: the
unit tests in `src/setup/tests.rs`, `src/device/discovery.rs` and `src/driver/lost_pairing.rs`,
default features; the remote-sim steps `setup_input`, `setup`, `abort_setup`, `configure` and
`backup_restore` against a real Apple TV; on the Remote, the setup with an IP address, a wrong
PIN and a cancel at the PIN page.

## Open Questions

None.
