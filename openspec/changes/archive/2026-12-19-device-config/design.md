# Design

## Context

Current State Analysis, measured at commit `3ba1d3e` (`main`):

- `src/config_store.rs` (562 lines without tests; 24 tests (5 property tests)) holds the device
  type and the files.
  - `DeviceConfig` (`:39-63`) has the pairing id (`id` in the file), `key`, `name`,
    `known_ids`, `address`, `manual_address`, `credentials`, `global_volume`, `siri_mode` and
    the unknown fields (`UnknownFields`, `:108`, flattened).
  - `DeviceConfig::check` (`:74-85`): the key belongs to the pairing id, and the name and each
    identifier are one line of at most `TEXT_CHARS` = 255 characters (`:31`).
  - The lenient `Deserialize` (`:158-254`): `id`, `key` and `credentials` are required
    (`:177-196`); the name falls back to the pairing id (`:198-201`); bad known ids are dropped
    (`:203-219`); a manual address without an address is turned off (`:224-227`); defaults
    `global_volume = true` (`:228`) and `SiriMode::Auto` (`:229-231`); one warning names the
    replaced fields (`:245-251`).
  - `device_key` (`:266-275`) and `fnv1a` (`:278-284`): `KEY_LEN` = 12 (`:29`).
  - `open_devices` (`:296-312`) opens the `DeviceStore` of the UC Rust integration library
    (`ucr-integration`); on an error it renames the file with `bad_path` (`:320-329`) and opens
    again. `remove_old_bad_files` (`:342-382`)
    keeps `BAD_KEEP` = 3 (`:315`).
  - `FileStore` (`:435-487`) and `write_files` (`:547-561`): one task writes and removes the
    cache files in order; `flush` (`:476-480`) waits for the queue. `move_caches`
    (`:504-544`) moves old cache files.
- `src/main.rs:83-88`: opens the devices in the configuration folder, moves the caches, starts
  the `FileStore` in the data folder; `:140` flushes it at the stop.
- `src/configuration.rs`: `config_home` and `data_home` come from the library helpers
  `config::config_dir` and `config::data_dir`.
- `src/driver/manager.rs` (store part, 32 tests (0 property tests) in the file):
  - `Learned` (`:89-134`) holds the found values; `apply_over` (`:123-133`) stores a value only
    where the stored device still has the value from before; `stores_address` (`:138-140`)
    keeps an entered address out of the store.
  - `keep_learned` (`:149-165`) keeps found values in memory over a setup write that did not
    change them.
  - `store_learned` (`:182-197`) writes with `DeviceStore::update` and logs a failure.
  - `Manager::config_changed` (`:750-790`) takes the found values of an actor, checks them
    (`:773-776`) and stores them; `Manager::updated` (`:534-577`) follows a store change.
  - `Manager::remove` (`:616-632`) deletes the cache of a device without an actor; an actor
    deletes its own cache at its stop (`src/device/actor/mod.rs:726-729`, `:767-768`).
- `src/device/actor/mod.rs:92-98`: `DeviceCache` has `apps` and `airplay_devices`; the actor
  saves it (`src/device/actor/playing.rs:674-680`).
- `src/device/discovery.rs:98-165`: `update_config` merges found identifiers, the name and a
  new address (only when the device does not have the stored address anymore).

The library (`ucr-integration` at `a27ce7a`) writes each file to a temporary file, renames it
and sets mode 600 on Unix (`config/mod.rs:236`), and skips a second device with the same id
with a warning (`config/devices.rs:60`).

## Goals / Non-Goals

**Goals:**

- One bad optional value never costs the user the pairings, and a file that cannot be read is
  kept aside, so that the pairing keys can be recovered.
- A value that a setup stored is never overwritten by a value that the running driver found
  before the setup.

**Non-Goals:**

- The setup pages that change the store (see `setup-flow` and `setup-backup-restore`).
- When a device connects again after a store change (see `device-connection`).
- The entity names that follow a new device name (see `entity-model`).

## Decisions

### Lenient read, strict for the three values that identify a device

Only the identifier, the key and the pairing key can make the file unreadable. Each of them is
needed to talk to the Apple TV or to keep the entity ids. Every other value has a safe default.
Commit `8ab2803` gives the reason: one bad value of one device made the whole file unreadable,
and the driver lost all pairings.

Alternative: strict check of every field (the behavior until `8ab2803`).
Rejected for that reason.

### A moved file instead of an overwrite

A file that cannot be read is renamed, so the next save does not overwrite it and a user or a
developer can still recover the pairing keys. At most 3 are kept so they do not fill the disk
(`3ba1d3e`). The time is UTC so that the names sort by time.

### Compare-and-set for found values

The running driver and a setup can store the same device at the same time. The manager
changes a value only where the stored device still has the value from before (`apply_over`),
in one `DeviceStore::update`. See ADR 0009 for the store of the library.

### Entered address only in memory

An address that the user entered is the user's choice; the driver must not replace it in the
file. The driver still needs the found address to reach the Apple TV, so it keeps it in memory.

### Caches in the data folder

Caches are data, not configuration (`3ba1d3e`). Old files move at the start so an update keeps
the app and output lists.

## Risks / Trade-offs

Failure Mode Analysis (files written to the config and data folder):

- [The driver stops during a write of `config.json`] → the library writes a temporary file and
  renames it; the file is old or new, never broken.
- [`config.json` is damaged] → moved to `config.json.bad-<time>`; the driver starts empty; the
  user runs the setup or restores a backup.
- [Moved files fill the disk] → only the newest 3 are kept.
- [A setup and a found value race] → compare-and-set per value; the setup value stays.
- [A found value is not storable] → `check` fails; the values are not stored or shown, a warning
  is logged; the actor keeps using them.
- [A cache write fails] → logged; the device keeps working and fills the lists again later.
- [The cache writer panics] → the driver stops and the Remote starts it again (see ADR 0008).
- [Many cache saves while the disk is slow] → the queue of the writer has no limit
  (`mpsc::unbounded_channel`, `src/config_store.rs:444`); each device saves only when its lists
  change, so the queue stays short in practice.
- [Known identifiers grow] → found identifiers are added and never removed
  (`src/device/discovery.rs:154-165`); a new set comes only after tvOS updates, so the list
  stays short in practice. There is no count limit.

Bounds: moved files 3; name and identifier 255 characters; key 12 characters. The cache queue
and the known identifier list have no limit (see above).

## Migration Plan

Nothing to migrate: this change records the behavior at `3ba1d3e`. Verification target: the
unit tests in `src/config_store.rs` and the store tests in `src/driver/manager.rs`, default
features; the source check of remote-sim for the moved-file log text; the remote-sim steps
`config_file` and `broken_config` against a real Apple TV. No step on the Remote.

## Open Questions

None.
