# ADR 0022 — Allocation tests guard the hot paths

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-21                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | `allocation-counter` in Cargo.toml, `src/util/mod.rs` (`alloc_count`), README.md "Development" |

## Context

Reason (reconstructed): the driver runs on the Remote, which has little memory and shares it with
its own services and the UI. Some code runs for each event of an Apple TV or each command of a
Remote, for example a position update of now playing and its entity change, the parse and plan of a
command, a future or stream item of the device actor, and showing the image of a new item. An
allocation that a change adds on such a path runs many times a minute, and a normal test does not
see it.

## Decision

**Tests named `alloc_…` count the allocations of these hot paths** with `util::alloc_count::measure`
(the crate `allocation-counter`, a dev dependency). They run with the other tests.

**The blocks limit is the measured value; the bytes limit is about 5 % above it**, because
other targets and Rust versions can allocate a little more. Each measured run does the work of one
real event. README.md, section "Development", says how to add a test.

Reason: choices of the maintainer. On 2026-11-24 the hot paths were chosen: "Now playing update,
Entity event build, Command parse+plan, Artwork URL". On 2026-12-02 the byte headroom was chosen:
"Blocks stay exact, bytes about 5% above measured", because this is robust across targets and Rust
versions and very small regressions pass.

Alternatives considered:

- **Exact byte counts.** Rejected on 2026-12-02: CI can break on a new Rust release with no code
  change.
- **No allocation tests; check allocations in reviews only.** Rejected (reconstructed): a review
  does not see an allocation that a change in another function adds.

## Consequences

**Positive**

- A new allocation on a hot path fails a test, with the measured numbers.

**Negative / costs**

- A change that adds a wanted allocation must update the limit.
- A small growth in bytes within the headroom passes.
