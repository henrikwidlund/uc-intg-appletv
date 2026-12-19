# ADR 0007 — A device connects only while a Remote uses it or a command needs it

|                |                                                                     |
| -------------- | ------------------------------------------------------------------- |
| **Status**     | Accepted                                                            |
| **Supersedes** | — (none)                                                            |
| **Date**       | 2026-12-19                                                          |
| **Deciders**   | uc-intg-appletv maintainers                                         |
| **Related**    | change `device-connection`, `cbc1727`, `7243edd`, PR #31 (`d4bc42d`), docs/ARCHITECTURE.md "Connection in the library" |

## Context

A driver can keep a connection to each configured device at all times, or connect only when the
device is needed. The Remote is in standby most of the time, runs on a battery, and leaves
standby when the user picks it up. An open connection to an Apple TV costs the Remote network
traffic and battery, and keeps sessions open on the Apple TV.

`cbc1727` ("connect only used devices") made the driver connect a device only when a Remote uses
it. That commit has no body, so the reasoning in this record is reconstructed from the code, its
comments and docs/ARCHITECTURE.md. `7243edd` made commands run in the background after a parameter
check, which includes the connect that a command starts. The port to `ucr-integration`
(PR #31, `d4bc42d`) took the "used" value from the library (`Wanted`: a Remote subscribed to an
entity of the device, is not in standby and did not send `disconnect`).

## Decision

**A device connects while a Remote uses it.** When a Remote starts to use the device, the link sends
`Connect`; when no Remote uses it anymore after that, the link sends `Disconnect`. A `Connect` while
connected reads the state again.

**A command also connects the device**, also when no Remote uses it, for example a command from a
macro or from the Remote core before `exit_standby`. The link sends no `Disconnect` for such a
connection: it stays until a Remote starts to use the device and stops again.

**A requested disconnect keeps the entity state**, so the entities do not show as unavailable
each time the Remote goes to standby and leaves it.

Alternatives considered:

- **Keep every device connected at all times.** Rejected: network traffic and battery use while
  the Remote is in standby, and open sessions on Apple TVs that nobody uses.
- **Disconnect after each command when no Remote uses the device.** Rejected: a macro with several
  steps would connect for each step.

## Consequences

**Positive**

- No network traffic and no open sessions while no Remote uses a device and no command needs it.

**Negative / costs**

- Each time the Remote leaves standby, the device connects again. The connect must be fast:
  Companion first (ADR 0006), the last endpoints first, fast tries while the Wi-Fi of the Remote
  comes up.
- The state can be old after the Remote leaves standby; the driver reads it again at each
  `Connect` while connected.
- A device connected by a command stays wanted, and is connected again after a loss, until a
  Remote starts to use the device and stops again, or until the driver stops.
