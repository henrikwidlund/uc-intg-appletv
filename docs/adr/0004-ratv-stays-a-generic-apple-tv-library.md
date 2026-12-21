# ADR 0004 — ratv stays a generic Apple TV library; driver policy stays in the driver

|                |                                                         |
| -------------- | ------------------------------------------------------- |
| **Status**     | Accepted                                                |
| **Supersedes** | — (none)                                                |
| **Date**       | 2026-12-19                                              |
| **Deciders**   | uc-intg-appletv maintainers                             |
| **Related**    | change `device-connection`, change `device-state-sync`, `15471d5`, `dd73ca3`, `4412453` |

## Context

The driver talks to the Apple TV with ratv, a Rust library for the Companion and MRP protocols that
the same maintainer writes. ratv is a general library that others can use. When the driver needs
something new, there are two places for it: ratv or the driver. Code that fits only this driver, or
only the host it runs on, would make ratv harder to use for others (reconstructed). Code that is
protocol behavior, kept in the driver, would not reach other ratv users, and copies would differ
from ratv.

The rule was not written down before the adoption of OpenSpec. The project context in
`openspec/config.yaml` now states it ("Sans-IO protocol work and generic Apple TV APIs belong in
ratv; driver-shaped APIs do not"). The maintainer (2026-11-28): "you should collaborate with the
ratv agent to find out what makes sense from both repos perspective. the ratv lib should not have
specific apis to fit the need of this driver, for example, ratv should not have logic to take care
of the systemd quirk where applying dhcp config resets the network connection". Choices of
2026-11-28 and 2026-12-20 moved protocol rules into ratv so that every ratv user gets them and one
rule is not kept in two copies. The code shows how the rule is applied: commits that moved protocol
rules into ratv (`15471d5` now playing helpers, `dd73ca3` the screensaver wake in `play_pause`,
`4412453` close on drop), the ratv option `ClientOptions::stall_timeout` with the default `None`,
and the driver check `errors::network_down` (`src/errors.rs`), whose doc says how it differs from
the ratv check.

## Decision

**ratv gets only what any ratv user needs, or what is Apple TV or tvOS protocol behavior.**
Examples: the protocol messages, now playing helpers, the power state that ratv keeps, closing a
connection when its handle is dropped.

**Policy stays in the driver**: retries, back-off, timing, app heuristics and host quirks. When
ratv needs a value for such a rule, it gets an option with a neutral default, and the driver sets
it. Examples:

- The reconnect waits, the 3 s window for a network that is not ready, the missing-protocol
  waits and the 3-timeouts rule are in the driver.
- The stall timeout of a connect step is a ratv option (`ClientOptions::stall_timeout`), which the
  driver sets to 0.5 s.
- The driver has its own check for a network of this computer that is down
  (`errors::network_down`), beside the wider ratv check.
- The Home Screen and wake clears of now playing are in the driver.

**Moves between ratv and the driver are agreed in both projects.**

Alternatives considered:

- **Put the driver rules into ratv.** Rejected: ratv would get APIs shaped for one driver.
- **Copy protocol helpers into the driver.** Rejected: the copies drift from ratv. A choice of
  2026-11-28 asked ratv for the helpers, for one rule in both projects, over keeping driver copies
  with their own margins.

## Consequences

**Positive**

- A tuning of the driver (for example a wait) needs no ratv release.
- ratv stays usable for others, and protocol rules are written once.

**Negative / costs**

- A new protocol need first goes to ratv, and the driver bumps its pinned revision.
- Reviews of a change ask where new code belongs.
