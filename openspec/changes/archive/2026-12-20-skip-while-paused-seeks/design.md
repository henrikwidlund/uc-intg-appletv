# Design

## Context

Current State Analysis, measured at commit `4f5bfbc` (`main`). See proposal.md - Why for the
motivation.

- `src/device/commands.rs`: the planner turns `Action::Skip(forward)` into `Call::Skip(seconds)`
  with the skip interval of the app (`:130-137`). `Sender` runs `Call::Skip(sec)` as
  `tv.skip(sec)` and `Call::Seek(to)` as `tv.seek(to)`.
- `src/device/actor/connect.rs`: `client_options` (`:92`) starts from `ClientOptions::default()`
  and sets the name and the stall time.
- `tools/remote-sim/src/oracle.rs`: the second connection also starts from
  `ClientOptions::default()` (`client_options`, `:80`).
- ratv at `eb855fe`: `AppleTv::skip` sends the MRP skip, or the Companion `SkipBy`, and seeks only
  when the app does not list the skip command.
- ratv at `863bc2b` adds `ClientOptions::seek_skips_while_paused`, default true: `AppleTv::skip`
  seeks while paused, keeps a chain of seek targets shared by the clones of a handle, and ends it
  on calls that can move the position (ratv ADR 0038, ratv change `skip-while-paused-seeks`).
- Device measurement (tvOS 27.2.1, Apple TV app, remote-sim steps `hold_pace` and `skip_ways`):
  after a pause from playing, MRP skip, Companion skip and the Right key are answered but do not
  move the position; skips less than about 4 s apart show no new position while paused, and at
  play the video jumps by all of them. A seek as the first command
  always moves and ends the lock. The position report shows a seek after up to about 1 s.
  A skip or seek that moves sometimes starts playback, also the plain MRP skip.

## Goals / Non-Goals

**Goals:**

- A skip while paused moves the position, also when held or tapped fast.

**Non-Goals:**

- Skips while playing: they work, and a seek while playing pauses the video in the Apple TV app.
- Own rules in the driver: ratv owns the rule, the chain of seeks and the list of skip-only apps.
- Stopping the playback that the app sometimes starts after a skip or seek while paused: the
  plain skip does it too.

## Decisions

- **Bump ratv and ratv-hap to `863bc2b` and keep the default.** The driver's `client_options`
  starts from `ClientOptions::default()`, so the option is on with no code change. Alternative:
  a copy of the rule in the driver. Rejected: only ratv sees every call that can move the
  position, so only ratv can end the chain in all of these places (ADR 0017).
- **The remote-sim second connection turns the option off.** Its probes (`skip_ways`,
  `hold_pace`) measure what the Apple TV does with a real skip. The driver rounds of `skip_ways`
  go through the driver and so through the ratv rule.

## Risks / Trade-offs

- [The app sometimes starts playback after a skip or seek while paused] → Seen with the plain
  skip too. Not fixed.
- [Apps in ratv's `skip_only_apps`, such as Disney+] → They keep the skip while paused, so the
  first skip after a pause can do nothing there.
- [A position change with another remote within a few seconds of a skip] → The next skip can
  build on the last target. Bounded by the short chain time of ratv.

## Migration Plan

- Verification: the driver unit tests, and the remote-sim step `skip_ways` against a real Apple
  TV (`--only skip_ways`, default features). The `driver skip` rounds must move the position.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
