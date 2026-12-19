# ADR 0013 — Siri uses Companion; MRP is a fallback and a setting for finding errors

|                |                                                                     |
| -------------- | ------------------------------------------------------------------- |
| **Status**     | Accepted                                                            |
| **Supersedes** | — (none)                                                            |
| **Date**       | 2026-12-19                                                          |
| **Deciders**   | uc-intg-appletv maintainers                                         |
| **Related**    | change `siri-voice`, capability `siri-voice`, PR #14 (`ef14442`), PR #13 (`a387356`), `574706d` |

## Context

An Apple TV takes Siri audio over two protocols: Companion, which the iPhone remote uses, and
MRP. The first versions of the driver sent Siri audio over MRP. On tvOS 27.2 and 27.2.1, Siri
over MRP starts and records, but does not hear the audio and gives no answer. On tvOS 26.6.1 and
27.3 it hears the audio (doc of the Siri audio path in ratv `crates/ratv/src/siri.rs`, and of
`SiriMode::Mrp` in `src/config_store.rs`). Companion Siri works on tvOS 27 (`574706d`).

The driver connects Companion first and MRP after it, so Companion is the protocol that is
there first after the Remote leaves standby.

## Decision

**Siri starts over Companion, as the iPhone remote does, and over MRP only when Companion is
not connected.** This is the Siri mode Auto, the default of each Apple TV (`ef14442`, PR #14).

A second mode, MRP only, uses MRP and waits for the MRP connect. It is a setting of each Apple
TV in the advanced setup. The setup label is `Siri protocol (change only to find errors)`
(`src/setup/pages.rs`), and the README says "_MRP only_ is only for finding errors".

Alternatives considered:

- **MRP only**, as the first versions of the driver had it. Rejected: Siri gives no answer on
  tvOS 27.2 and 27.2.1.
- **Siri timing test modes** (PR #13, `a387356`): settings for the pace of the Siri audio and a
  release delay. Removed in `574706d`, when Siri over Companion worked on tvOS 27. The reason
  they were tried is reconstructed: to find why MRP Siri did not answer.
- **Companion only, no MRP fallback.** Rejected. The reason is reconstructed: MRP can still
  start Siri on an Apple TV where Companion is not connected.

## Consequences

**Positive**

- Siri works on current tvOS, and it can start soon after the Remote leaves standby, because
  Companion connects first.
- Users keep the default; the setting is not needed in normal use.

**Negative / costs**

- Two Siri paths stay in the driver and in its tests.
- A user who sets MRP only can get a Siri that does not answer on tvOS 27.2 and 27.2.1. The setup
  label and the README say that MRP only is for finding errors.
