# Architecture Decision Records

An **ADR** records _one_ architectural or engineering decision, its context, and its consequences.
The reasons stay available after the people who made the decision have left the project. When a
future reader asks "why did we do it this way?", an ADR has the answer, so nobody has to remember
it.

These are the project's **durable** decisions. They are outside `openspec/` on purpose: a change
ends when it is archived, a decision does not. The OpenSpec `spec-driven-with-adr` schema writes and
reviews them here — its design and adr steps follow the `Supersedes:` links to know which ADRs are
in force. See [docs/workflow.md](../workflow.md) and
[openspec/README.md](../../openspec/README.md).

## Conventions

- **Path & naming:** `docs/adr/NNNN-short-kebab-slug.md`, `NNNN` zero-padded, increasing, never
  reused and never renamed after merge (they get linked).
- **One decision per record.** If it needs two decisions, it needs two ADRs.
- **Format:** title, a small status/date/supersedes header table, then Context / Decision /
  Consequences.
- **Immutable once accepted.** Do not edit an accepted ADR — record a **new** ADR whose
  `Status` is "accepted, supersedes ADR-NNNN" and whose `Supersedes:` field names the prior one;
  leave the old file unchanged. ADRs are history.
- **Partial supersede.** A new ADR can replace only some parts of an old one. Its `Supersedes:`
  field then names them, for example "ADR NNNN, only item 2". The rest of the old ADR stays in
  force. The new ADR's `Status` then is, for example, "accepted, supersedes part of ADR-NNNN".
- **Keep it short.** An ADR is 10–20 minutes of writing. If it is taking an afternoon, it is
  probably a change, not an ADR.

## Index

| ADR                            | Title                                                               | Status   |
| ------------------------------ | ------------------------------------------------------------------- | -------- |
| [0001](0001-adopt-openspec.md) | Adopt OpenSpec (`spec-driven-with-adr`) as the spec-driven workflow | Accepted |
| [0002](0002-the-driver-builds-on-the-uc-rust-integration-library.md) | The driver builds on the UC Rust integration library, not on its own Integration API server | Accepted |
| [0003](0003-each-apple-tv-is-one-actor-task-on-one-thread.md) | Each Apple TV is one actor task on a single-thread runtime | Accepted |
| [0004](0004-ratv-stays-a-generic-apple-tv-library.md) | ratv stays a generic Apple TV library; driver policy stays in the driver | Accepted |
| [0005](0005-the-actor-keeps-its-own-connect-loop.md) | The device actor keeps its own connect loop instead of the library Supervisor | Accepted, longest wait superseded by 0018 |
| [0006](0006-companion-connects-first-and-mrp-joins-after.md) | Companion connects first; MRP joins in the background | Accepted |
| [0007](0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md) | A device connects only while a Remote uses it or a command needs it | Accepted |
| [0008](0008-a-panic-restarts-only-its-device.md) | A panic restarts only its device; a panic of shared tasks stops the driver | Accepted |
| [0009](0009-setup-runs-on-the-library-device-setup-flow.md) | The setup runs on the library device setup flow and device store | Accepted |
| [0010](0010-the-remote-build-is-a-static-musl-binary.md) | The Remote build is a static musl binary | Accepted |
| [0011](0011-a-command-is-answered-when-the-device-accepts-it.md) | A command is answered when the device accepts it, not when it ends | Accepted, 503 for a full queue superseded by 0024, 501 for a command without an Apple TV command superseded by 0028 |
| [0012](0012-press-and-hold-is-off-by-default.md) | Press-and-hold is off by default and turned on with `UC_PRESS_AND_HOLD` | Accepted, which entity has the feature superseded by 0030 |
| [0013](0013-siri-uses-companion-mrp-is-a-fallback.md) | Siri uses Companion; MRP is a fallback and a setting for finding errors | Accepted |
| [0014](0014-the-media-player-keeps-its-volume-features.md) | The media player keeps its volume features when the Apple TV cannot change the volume | Accepted |
| [0015](0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md) | Image bytes go to the library artwork store; Apple CDN URLs go to the Remote as they are | Accepted |
| [0016](0016-the-driver-shows-what-the-apple-tv-reports.md) | The driver shows what the Apple TV reports and does not hide or invent media data | Accepted |
| [0017](0017-a-skip-while-paused-is-a-seek.md) | A skip while paused is sent as a seek | Accepted |
| [0018](0018-the-reconnect-wait-is-at-most-5-s.md) | The reconnect wait is at most 5 s | Accepted, supersedes 0005 (longest wait) |
| [0019](0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md) | A fix for an Apple TV case waits for data from a real device, except a small safe fix | Accepted |
| [0020](0020-releases-come-from-pushed-tags.md) | Releases come from pushed tags; CHANGELOG.md is the only source of the release notes | Accepted, Docker attestation job superseded by 0025, Docker image without release notes superseded by 0029 |
| [0021](0021-every-ci-job-has-a-time-limit.md) | Every CI job has a time limit | Accepted |
| [0022](0022-allocation-tests-guard-the-hot-paths.md) | Allocation tests guard the hot paths | Accepted |
| [0023](0023-tests-wait-with-one-limit.md) | Tests wait for events with one limit, checked by a guard test | Accepted |
| [0024](0024-a-full-command-queue-answers-ok.md) | A full command queue answers OK and logs a warning | Accepted, supersedes part of 0011 (503 for a full queue), 501 for a command without an Apple TV command superseded by 0028 |
| [0025](0025-the-docker-image-is-attested-in-its-own-job.md) | The Docker image is attested in its own job | Accepted, supersedes part of 0020 (Docker attestation job) |
| [0026](0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md) | The driver browses the user's Apple Music library with the Apple Music REST API | Proposed |
| [0027](0027-how-the-musickit-developer-token-reaches-the-driver.md) | How the MusicKit developer token reaches the driver | Proposed, two options |
| [0028](0028-a-command-without-an-apple-tv-command-answers-ok.md) | A command without an Apple TV command answers OK and is logged | Accepted, supersedes part of 0011 and 0024 (501 for a command without an Apple TV command) |
| [0029](0029-a-tag-without-release-notes-gets-no-docker-image.md) | A tag without release notes gets no Docker image | Accepted, supersedes part of 0020 (Docker image without release notes) |
| [0030](0030-press-and-hold-of-the-media-player-uses-the-same-switch.md) | Press-and-hold of the media player uses the switch of the remote entity | Accepted, supersedes part of 0012 (which entity has the feature) |
