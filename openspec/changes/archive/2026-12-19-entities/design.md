# Design

## Context

See proposal.md - Why. This change records existing behavior; the design describes where it
lives and why it is built this way.

Current State Analysis, measured at commit `3ba1d3e` (`main`):

- Entity kinds: `EntityKind` with `SelectKind` (10 variants, `src/entities/mod.rs:41`) and
  `SensorKind` (13 variants, `src/entities/mod.rs:59`). `EntityKind::all()`
  (`src/entities/mod.rs:87`) gives the media player, the remote, the voice assistant, then the
  selects and the sensors: 26 kinds.
- Ids: `EntityKind::entity_id` (`src/entities/mod.rs:106`). The key has `KEY_LEN` = 12
  characters (`src/config_store.rs:29`, made by `device_key`, `src/config_store.rs:266`). The
  module doc (`src/entities/mod.rs:6`) says the longest id has 34 characters; the test limit
  `MAX_ENTITY_ID_LEN` is 36 (`src/entities/mod.rs:34`), a rule of the driver.
- Names: `entity_name_suffix` and `entity_name` (`src/entities/mod.rs:142`, `:178`).
- Adding and renaming: `add_entities` adds the media player, remote, voice assistant, selects and
  sensors in this order (`src/driver/manager.rs:805`); `redefine` gives them a new name
  (`src/driver/manager.rs:866`), called on a rename by a setup (`src/driver/manager.rs:571`) or
  by a found name (`src/driver/manager.rs:781`). The library keeps the entities in a map ordered
  by id, so the Remote gets them in id order.
- Changes: `entities::change` (`src/entities/mod.rs:128`) builds the update of one entity from
  the snapshot and the dirty groups; `select::update` (`src/entities/select.rs:79`) and
  `sensor::update` (`src/entities/sensor.rs:56`) build only the attributes of the dirty groups.
- Select options and current option: `select::options` (`src/entities/select.rs:113`),
  `select::current` (`src/entities/select.rs:141`), unique names with `unique`
  (`src/entities/select.rs:362`), shuffle and repeat tables (`src/entities/select.rs:23`, `:29`),
  rate names `rate_name` (`src/entities/select.rs:351`).
- Output groups: `Snapshot::rebuild_output_combos` (`src/device/state.rs:980`) with
  `MAX_COMBOS` = 64 (`src/device/state.rs:130`) and `MAX_GROUP` = 4 (`src/device/state.rs:132`).
  Apps are sorted in `Snapshot::set_apps` (`src/device/state.rs:814`).
- Select commands: `select::parse` (`src/entities/select.rs:199`) and `select::resolve`
  (`src/entities/select.rs:214`); `Planner::select` (`src/device/commands.rs:254`) turns the
  index into an Apple TV call when the command runs, after the answer.
- Sensors: `sensor::entity`, `mirror`, `value`, `is_live`, `episode`, `audio_format`
  (`src/entities/sensor.rs:14`, `:31`, `:80`, `:121`, `:131`, `:156`).
- App select after a screen change: the actor drops the opened app when the screen settles
  (`SCREEN_SETTLE` = 1.5 s after the last screen event) more than `LAUNCH_GRACE` = 5 s after the
  launch (`src/device/actor/playing.rs:376` to `:381`, `:29`, `:35`). A connect that finds
  no player starts the same check (`check_no_player`, `:422`).
- Speeds: the list comes from ratv `NowPlaying::playback_speeds`, which keeps speeds above 0 and
  up to 2.0, adds 1.0, and gives an empty list when only 1.0 is left. `Snapshot::update_rates`
  (`src/device/state.rs:431`) keeps it empty when the app has the rate command off.
- Tests: 8 tests (0 property tests) in `src/entities/mod.rs`, 19 tests (1 property test) in
  `src/entities/select.rs`, 6 tests (0 property tests) in `src/entities/sensor.rs`, and
  `output_combinations_have_whole_sizes_only` in `src/device/state.rs`.

## Goals / Non-Goals

**Goals:**

- Record the entity set, ids and names, which must not change without a migration, because
  activities on the Remote use the ids.
- Record the select and sensor values so that a change of them is a visible spec change.

**Non-Goals:**

- When updates are sent and which attributes are left out because they did not change
  (`device-state-sync`).
- The connection state that makes an entity unavailable (`remote-presence`).
- The remote, voice assistant and media player entities (their own capabilities).

## Decisions

### Ids from the device key, with the kind as suffix

The id has the entity type first, so the Remote and the library sort the entities by type. The
12-character key is stable for a device (see `device-store`), so a rename or a new address keeps
the ids. The suffix of a select or sensor is the snake case name of its kind. Alternative: a
counter or the device name in the id. Rejected: a rename would break activities.

### Unique names instead of hidden duplicates

Two apps, outputs, accounts or tracks can have the same name. The Remote selects by name, so
the driver adds ` (2)`, ` (3)` to the later ones. The media player uses the same names for its
source and sound mode lists, so both entities agree on which entry a name means. Alternative:
leave out the duplicates. Rejected: the second entry could not be chosen.

### Output groups of whole sizes only

The number of groups grows fast with the number of AirPlay devices. The list adds a group size
only when all of its groups fit in 64 entries, so a user sees either all groups of a size or
none. The current group is always shown, as one more entry. Alternative: cut the list at 64.
Rejected: some groups of a size would be missing without a rule the user can see.

### Values the Apple TV does not report

The Apple TV does not report the app in front or the current account. The app select shows the
app opened through the driver until another app plays media or a screen change settles more
than 5 s after the launch; the account select shows the last account chosen through the driver.
It shows what the driver set and does not guess the value; see ADR 0016.

### Select errors after the answer

A select command is answered when the actor accepts it (see `command-execution`, ADR 0011). The
option is resolved when the command runs, with the state of that moment, so an error such as
`Invalid option` is only logged.

## Risks / Trade-offs

- [The Remote keeps an old definition after a driver update] → the README tells the user to add
  the media player and the remote again for new features; selects and sensors have no features.
- [A select command for an option that just left the list] → accepted, then logged as
  `Invalid option`; the Remote shows the new list with the next change.
- [Many AirPlay devices] → at most 65 entries in the audio output select (64 and the current
  group).

## Migration Plan

Nothing to migrate. Verification target: the unit tests named above (`cargo test --locked`,
default features). Covered by the remote-sim steps `entities`, `states`, `values`, `app_select`,
`languages` and `speed` (they need a real Apple TV).

## Open Questions

None.
