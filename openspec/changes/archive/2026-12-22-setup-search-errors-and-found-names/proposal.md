# Proposal

## Why

Three points of the setup are hard on the user:

- The name of a found Apple TV comes from the network as it is. A name with a control character
  breaks log lines, and the setup fails after the PIN, because such a device cannot be stored. The
  running driver has the same problem at each connect: it warns that the found values are not
  saved. A found Apple TV with an empty identifier equals the item `Not in the list: no change` of
  the options page, so the device is linked by mistake.
- A failed search always ends the setup with the error kind `OTHER`, also for a timeout or a
  network error. A failed pairing already keeps the kind.
- `Pair a device again` searches for the Apple TV with no page, so the Remote shows nothing for
  several seconds.

## What Changes

- The setup and the running driver remove the characters that break a log line from a found name,
  and cut it to 255 characters. The setup does the same for the model.
- A found name that is then empty: the setup takes the model as the name, or `Apple TV` when the
  model is empty too. The running driver keeps the stored name.
- Identifiers are never changed. A found Apple TV whose main identifier is empty or cannot be
  stored is left out of the setup. Such a further identifier is not stored.
- The log writes a found name and model in quotes, with escapes.
- A failed search ends the setup with `TIMEOUT`, `CONNECTION_REFUSED` or `OTHER`, by its error.
  The text stays.
- `Pair a device again` shows the page `Searching for Apple TV devices` during its search.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `setup-flow`: found names are cleaned, a found Apple TV without a name gets one (a new
  requirement), Apple TVs without a usable identifier are left out, the error kind of a failed
  search follows the error, and `Pair a device again` shows the search page (a new requirement;
  `Pair a device again keeps the device` stays as it is).
- `device-store`: a found name is cleaned before it is stored, and an identifier that cannot be
  stored is left out.

## Impact

- Integration API messages: `driver_setup_change` (the error kind of a failed search, the wait
  page of `Pair a device again`).
- Apple TV protocols: none. The mDNS answers are read as before.
- No tvOS version dependency. No test device showed a name with a control character or an empty
  identifier (ADR 0019, small safe fix).
- Code: `src/setup/mod.rs`, `src/setup/tests.rs`, `src/device/discovery.rs`, `src/logging.rs`,
  `src/config_store.rs`, `docs/ARCHITECTURE.md`, `CHANGELOG.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
