# ADR 0009 — The setup runs on the library device setup flow and device store

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-19                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | change `setup-flow`, ADR 0002, PR #31 (`d4bc42d`), `8ab2803`, unfoldedcircle/integration-rust-sdk#119, unfoldedcircle/integration-rust-sdk#150 |

## Context

After the move to the UC Rust integration library (`ucr-integration`, ADR 0002), the driver still
had its own setup flow with its own pages, and its own code for `config.json` with a writer thread.
The library then added a standard device setup flow (`DeviceSetupFlow`,
unfoldedcircle/integration-rust-sdk#119) with the menu, the search, the choice, the device page,
remove, reset, backup and restore, and a device store (`DeviceStore`) with a stream of changes. The
library later redesigned this flow (unfoldedcircle/integration-rust-sdk#150): the normal path
searches at once, and an advanced setup gives the address page, backup and restore. The driver
follows the redesigned flow (`d4bc42d`).

The commits of PR #31 ("Move the setup to the library device flow", "Move to the redesigned
library setup flow", "Bump ucr-integration to main 162a665") say what changed. The reasons for
the move are not written there. The reasons below name their source; a reason without one is
reconstructed.

## Decision

**The setup runs on `DeviceSetupFlow`.** The driver gives it only the Apple TV steps: the
search, the pairing with the PIN page, the device page after the PIN, the own actions
`Configure a device` and `Pair a device again`, the mark of a device that must be paired again,
and the merge of found values.

**The devices are kept in the library `DeviceStore`; the cache files in its `ConfigStore`.**
`config.json` stays a plain JSON list of devices, so no file migration is needed. The device
manager follows the changes of the store.

**Found values are stored compare-and-set.** The running driver stores a found name,
identifiers or address only where the stored device still has the value from before, and the
merge hook of the flow keeps found values that a setup did not change.

**Backups of earlier versions are not restored.** The backup is the device list of
`config.json`. A backup of the format before the move (`{"version":1,"devices":[...]}`) is
refused; the user makes a new backup after the update.

Reasons:

- Less own code to review and to keep up to date with the library. The maintainer (2026-12-12):
  "use the new code in the lib and remove what we have here ...".
- The maintainer worked on the library flow (unfoldedcircle/integration-rust-sdk#119) so that
  the driver would use it. The maintainer (2026-12-14): "what, we're not using their setup flow
  either? that was the point of working on the code in 119?"
- (reconstructed) The same setup pages as other drivers, with the common pages translated.
- (reconstructed) The manager follows one stream of store changes, so the setup and the running
  driver use one place to write devices.
- A restore of an old backup during the update is a rare case. The maintainer (2026-12-15): "we
  should not support restore from a different format, ... since the usecase for having to restore
  while doing an upgrade is an extreme edge case." Reason (reconstructed), also: a reader for the
  old backup format would be code for a one-time step that a new backup also does.

Alternatives considered:

- **Keep the own setup flow and device file code.** Rejected for the reasons above. It was the
  approach until PR #31.
- **An own action that restores old backups.** Rejected: see the last reason.
- **A strict read of each device of `config.json`.** The behavior until `8ab2803`. One bad value
  of one device made the file unreadable and the driver lost all pairings, so the read is lenient
  except for the identifier, the key and the pairing key (see capability `device-store`).

## Consequences

**Positive**

- Users get the common setup pages of the library, in their language.
- A setup and the running driver cannot overwrite each other's changes.
- A restore can be made in a first setup, from the advanced setup.

**Negative / costs**

- The devices are listed in the order in which they were added, not by name.
- The Apple TV pages and some texts are English only.
- An old backup cannot be restored.
- Changes of the library flow change the setup that users see; each library bump needs a check
  of the setup.
