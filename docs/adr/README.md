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

## How to read an ADR

- **Start at the [index](#index).** The `Status` line inside an ADR file is never updated. Only
  the row of the ADR in the index says whether a later ADR replaced the ADR or a part of it.
- **Header table.** `Supersedes` names the older ADRs, or the parts of them, that this ADR
  replaces. `Related` names the OpenSpec change, commits, files and other ADRs that belong to the
  decision.
- **Sections.** Context, Decision and Consequences. The rejected options are under "Alternatives
  considered" in the Decision section. A proposed ADR that is not decided has an "Options"
  section in place of the Decision section.
- **capability `name`**, for example capability `press-and-hold`, names a spec. `name` is the
  folder of the spec: `openspec/specs/<name>/spec.md`.
- **change `<slug>`** names an OpenSpec change. After the change is archived, its folder is
  `openspec/changes/archive/<date>-<slug>/`; before that, `openspec/changes/<slug>/`.
- **"reconstructed"** marks a reason that was not written down when the decision was made. It was
  written later.
- **Terms.** The words that the ADRs use for the parts of the driver are explained in the
  [terms list](../ARCHITECTURE.md#terms).

## Conventions

These rules hold for new ADRs. Older ADRs are not changed to meet them.

- **Path & naming:** `docs/adr/NNNN-short-kebab-slug.md`, `NNNN` zero-padded, increasing, never
  reused and never renamed after merge (they get linked).
- **One decision per record.** If it needs two decisions, it needs two ADRs. A title with "and"
  or "with" can be a sign that the record holds two decisions. Check it, and split the record if
  it does.
- **Format:** title, a small status/date/supersedes header table, then Context / Decision /
  Consequences.
- **Immutable once accepted.** Do not edit an accepted ADR — record a **new** ADR whose
  `Status` is "accepted, supersedes ADR-NNNN" and whose `Supersedes:` field names the prior one;
  leave the old file unchanged. ADRs are history. The `Status` line of the old file is not updated
  either: add the supersede to the rows of both ADRs in the [index](#index).
- **Partial supersede.** A new ADR can replace only some parts of an old one. Its `Supersedes:`
  field then names them, for example "ADR NNNN, only item 2". The rest of the old ADR stays in
  force. The new ADR's `Status` then is, for example, "accepted, supersedes part of ADR-NNNN".
- **A reference to an ADR is a link** to the file of that ADR, in `Supersedes`, in `Related` and
  in the text. The `Status` line has the number only.
- **An ADR of another repository** is cited with the name of the repository and a full link,
  never as a bare "ADR NNNN".
- **Cite the commit or the name of the change**, not `[Unreleased]` of `CHANGELOG.md`: a release
  moves that section to its version.
- **Full words.** State each reason and each rejected option in full words. Do not point to
  option labels, to notes of a talk or to finding ids that are not in the repository.
- **Index.** Add each new ADR to the table and to at least one topic in the [index](#index).
- **Keep it short.** An ADR takes 10–20 minutes to write. If it takes much longer, it is
  probably a change, not an ADR.

## Index

The `Status` line inside an ADR file is never updated. The row in this index says whether a later
ADR replaced the ADR or a part of it. Read the row before you rely on an ADR.

### By topic

Each ADR is in at least one topic. "(superseded)" marks an ADR that a later ADR replaced in full.

- **Workflow:**
  [0001](0001-adopt-openspec.md)
- **Libraries and their boundary:**
  [0002](0002-the-driver-builds-on-the-uc-rust-integration-library.md),
  [0004](0004-ratv-stays-a-generic-apple-tv-library.md),
  [0009](0009-setup-runs-on-the-library-device-setup-flow.md),
  [0015](0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md)
- **Tasks and panics:**
  [0003](0003-each-apple-tv-is-one-actor-task-on-one-thread.md),
  [0008](0008-a-panic-restarts-only-its-device.md)
- **Device connection:**
  [0005](0005-the-actor-keeps-its-own-connect-loop.md),
  [0006](0006-companion-connects-first-and-mrp-joins-after.md),
  [0007](0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md),
  [0018](0018-the-reconnect-wait-is-at-most-5-s.md),
  [0034](0034-the-command-that-finds-the-end-of-a-standby-first-sends-standbyended-before-itself.md),
  [0036](0036-the-airplay-password-is-stored-with-the-device.md),
  [0037](0037-home-only-access-is-not-an-error-state.md).
  For the wait between failed connects, read 0005, then 0018. For the MRP join and the tries for
  a missing protocol, read 0006, then 0036 and 0037. The rules as they are: the spec
  [device-connection](../../openspec/specs/device-connection/spec.md), and
  [Reconnect](../ARCHITECTURE.md#reconnect) and
  [Missing protocol](../ARCHITECTURE.md#missing-protocol) in `docs/ARCHITECTURE.md`.
- **Setup and stored data:**
  [0009](0009-setup-runs-on-the-library-device-setup-flow.md),
  [0036](0036-the-airplay-password-is-stored-with-the-device.md),
  [0037](0037-home-only-access-is-not-an-error-state.md)
- **Command answers:**
  [0011](0011-a-command-is-answered-when-the-device-accepts-it.md),
  [0024](0024-a-full-command-queue-answers-ok.md),
  [0028](0028-a-command-without-an-apple-tv-command-answers-ok.md),
  [0033](0033-shuffle-and-repeat-that-the-app-does-not-list-answer-ok.md),
  [0034](0034-the-command-that-finds-the-end-of-a-standby-first-sends-standbyended-before-itself.md).
  For the code of an answer, read 0011, then 0024, 0028 and 0033. The rule as it is: the
  requirement "Error codes of the answer" in the spec
  [command-execution](../../openspec/specs/command-execution/spec.md), and
  [Answers](../ARCHITECTURE.md#answers) in `docs/ARCHITECTURE.md`.
- **Press-and-hold:**
  [0012](0012-press-and-hold-is-off-by-default.md),
  [0030](0030-press-and-hold-of-the-media-player-uses-the-same-switch.md).
  Read 0012, then 0030. The rule as it is: the spec
  [press-and-hold](../../openspec/specs/press-and-hold/spec.md), and
  [Press-and-hold](../ARCHITECTURE.md#press-and-hold) in `docs/ARCHITECTURE.md`.
- **Siri:**
  [0013](0013-siri-uses-companion-mrp-is-a-fallback.md),
  [0038](0038-siri-has-no-protocol-setting.md)
- **Media player features:**
  [0014](0014-the-media-player-keeps-its-volume-features.md) (superseded),
  [0032](0032-mute-toggle-presses-the-mute-key-when-the-apple-tv-cannot-set-mute.md),
  [0033](0033-shuffle-and-repeat-that-the-app-does-not-list-answer-ok.md),
  [0035](0035-the-media-player-features-follow-what-the-apple-tv-reports.md),
  [0039](0039-the-search-features-follow-the-apple-music-developer-token.md).
  For the volume and mute features, read 0032, then 0035. For the shuffle and repeat features,
  read 0033, then 0035. For the search features, read 0039. The rule as it is: the spec
  [media-player](../../openspec/specs/media-player/spec.md), and
  [Media player features](../ARCHITECTURE.md#media-player-features) in `docs/ARCHITECTURE.md`.
- **Media data and images:**
  [0015](0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md),
  [0016](0016-the-driver-shows-what-the-apple-tv-reports.md),
  [0017](0017-a-skip-while-paused-is-a-seek.md),
  [0031](0031-an-item-without-an-image-shows-the-icon-of-its-app.md)
- **Apple Music browse (proposed):**
  [0026](0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md),
  [0027](0027-how-the-musickit-developer-token-reaches-the-driver.md),
  [0039](0039-the-search-features-follow-the-apple-music-developer-token.md)
- **Fixes for Apple TV cases:**
  [0019](0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md)
- **Build, release and CI:**
  [0010](0010-the-remote-build-is-a-static-musl-binary.md),
  [0020](0020-releases-come-from-pushed-tags.md),
  [0021](0021-every-ci-job-has-a-time-limit.md),
  [0025](0025-the-docker-image-is-attested-in-its-own-job.md),
  [0029](0029-a-tag-without-release-notes-gets-no-docker-image.md).
  For the Docker image of a release, read 0020, then 0025 and 0029. The rule as it is: the spec
  [packaging-and-release](../../openspec/specs/packaging-and-release/spec.md).
- **Tests:**
  [0022](0022-allocation-tests-guard-the-hot-paths.md),
  [0023](0023-tests-wait-with-one-limit.md)

### By number

The `Status` column uses these forms:

- "Accepted": the whole ADR is in force.
- "Proposed": the ADR is not decided and not in force.
- "Superseded by": the named ADR replaced the whole ADR.
- "Part superseded by": the named ADR replaced a part. The `Supersedes` field of the named ADR
  says which part. The rest is in force.
- "Supersedes" and "supersedes part of": the ADR replaced the named ADR, or a part of it.

| ADR                            | Title                                                               | Status   |
| ------------------------------ | ------------------------------------------------------------------- | -------- |
| [0001](0001-adopt-openspec.md) | Adopt OpenSpec (`spec-driven-with-adr`) as the spec-driven workflow | Accepted |
| [0002](0002-the-driver-builds-on-the-uc-rust-integration-library.md) | The driver builds on the UC Rust integration library, not on its own Integration API server | Accepted |
| [0003](0003-each-apple-tv-is-one-actor-task-on-one-thread.md) | Each Apple TV is one actor task on a single-thread runtime | Accepted |
| [0004](0004-ratv-stays-a-generic-apple-tv-library.md) | ratv stays a generic Apple TV library; driver policy stays in the driver | Accepted |
| [0005](0005-the-actor-keeps-its-own-connect-loop.md) | The device actor keeps its own connect loop instead of the library Supervisor | Accepted; part superseded by [0018](0018-the-reconnect-wait-is-at-most-5-s.md) |
| [0006](0006-companion-connects-first-and-mrp-joins-after.md) | Companion connects first; MRP joins in the background | Accepted; part superseded by [0036](0036-the-airplay-password-is-stored-with-the-device.md), [0037](0037-home-only-access-is-not-an-error-state.md) |
| [0007](0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md) | A device connects only while a Remote uses it or a command needs it | Accepted |
| [0008](0008-a-panic-restarts-only-its-device.md) | A panic restarts only its device; a panic of shared tasks stops the driver | Accepted |
| [0009](0009-setup-runs-on-the-library-device-setup-flow.md) | The setup runs on the library device setup flow and device store | Accepted |
| [0010](0010-the-remote-build-is-a-static-musl-binary.md) | The Remote build is a static musl binary | Accepted |
| [0011](0011-a-command-is-answered-when-the-device-accepts-it.md) | A command is answered when the device accepts it, not when it ends | Accepted; part superseded by [0024](0024-a-full-command-queue-answers-ok.md), [0028](0028-a-command-without-an-apple-tv-command-answers-ok.md), [0033](0033-shuffle-and-repeat-that-the-app-does-not-list-answer-ok.md) |
| [0012](0012-press-and-hold-is-off-by-default.md) | Press-and-hold is off by default and turned on with `UC_PRESS_AND_HOLD` | Accepted; part superseded by [0030](0030-press-and-hold-of-the-media-player-uses-the-same-switch.md) |
| [0013](0013-siri-uses-companion-mrp-is-a-fallback.md) | Siri uses Companion; MRP is a fallback and a setting for finding errors | Accepted; part superseded by [0038](0038-siri-has-no-protocol-setting.md) |
| [0014](0014-the-media-player-keeps-its-volume-features.md) | The media player keeps its volume features when the Apple TV cannot change the volume | Superseded by [0032](0032-mute-toggle-presses-the-mute-key-when-the-apple-tv-cannot-set-mute.md) |
| [0015](0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md) | Image bytes go to the library artwork store; Apple CDN URLs go to the Remote as they are | Accepted |
| [0016](0016-the-driver-shows-what-the-apple-tv-reports.md) | The driver shows what the Apple TV reports and does not hide or invent media data | Accepted |
| [0017](0017-a-skip-while-paused-is-a-seek.md) | A skip while paused is sent as a seek | Accepted |
| [0018](0018-the-reconnect-wait-is-at-most-5-s.md) | The reconnect wait is at most 5 s | Accepted; supersedes part of [0005](0005-the-actor-keeps-its-own-connect-loop.md) |
| [0019](0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md) | A fix for an Apple TV case waits for data from a real device, except a small safe fix | Accepted |
| [0020](0020-releases-come-from-pushed-tags.md) | Releases come from pushed tags; CHANGELOG.md is the only source of the release notes | Accepted; part superseded by [0025](0025-the-docker-image-is-attested-in-its-own-job.md), [0029](0029-a-tag-without-release-notes-gets-no-docker-image.md) |
| [0021](0021-every-ci-job-has-a-time-limit.md) | Every CI job has a time limit | Accepted |
| [0022](0022-allocation-tests-guard-the-hot-paths.md) | Allocation tests guard the hot paths | Accepted |
| [0023](0023-tests-wait-with-one-limit.md) | Tests wait for events with one limit, checked by a guard test | Accepted |
| [0024](0024-a-full-command-queue-answers-ok.md) | A full command queue answers OK and logs a warning | Accepted; part superseded by [0028](0028-a-command-without-an-apple-tv-command-answers-ok.md); supersedes part of [0011](0011-a-command-is-answered-when-the-device-accepts-it.md) |
| [0025](0025-the-docker-image-is-attested-in-its-own-job.md) | The Docker image is attested in its own job | Accepted; supersedes part of [0020](0020-releases-come-from-pushed-tags.md) |
| [0026](0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md) | The driver browses the Apple Music catalog and the user's library with the Apple Music REST API | Proposed |
| [0027](0027-how-the-musickit-developer-token-reaches-the-driver.md) | How the MusicKit developer token reaches the driver | Proposed, two options |
| [0028](0028-a-command-without-an-apple-tv-command-answers-ok.md) | A command without an Apple TV command answers OK and is logged | Accepted; part superseded by [0033](0033-shuffle-and-repeat-that-the-app-does-not-list-answer-ok.md); supersedes part of [0011](0011-a-command-is-answered-when-the-device-accepts-it.md), [0024](0024-a-full-command-queue-answers-ok.md) |
| [0029](0029-a-tag-without-release-notes-gets-no-docker-image.md) | A tag without release notes gets no Docker image | Accepted; supersedes part of [0020](0020-releases-come-from-pushed-tags.md) |
| [0030](0030-press-and-hold-of-the-media-player-uses-the-same-switch.md) | Press-and-hold of the media player uses the switch of the remote entity | Accepted; supersedes part of [0012](0012-press-and-hold-is-off-by-default.md) |
| [0031](0031-an-item-without-an-image-shows-the-icon-of-its-app.md) | An item without an image shows the icon of its app | Accepted |
| [0032](0032-mute-toggle-presses-the-mute-key-when-the-apple-tv-cannot-set-mute.md) | The media player keeps its volume features, and mute toggle presses the Mute key when the Apple TV cannot set mute | Accepted; part superseded by [0035](0035-the-media-player-features-follow-what-the-apple-tv-reports.md); supersedes [0014](0014-the-media-player-keeps-its-volume-features.md) |
| [0033](0033-shuffle-and-repeat-that-the-app-does-not-list-answer-ok.md) | Shuffle and repeat that the app does not list answer OK and are logged | Accepted; part superseded by [0035](0035-the-media-player-features-follow-what-the-apple-tv-reports.md); supersedes part of [0011](0011-a-command-is-answered-when-the-device-accepts-it.md), [0028](0028-a-command-without-an-apple-tv-command-answers-ok.md) |
| [0034](0034-the-command-that-finds-the-end-of-a-standby-first-sends-standbyended-before-itself.md) | The command that finds the end of a standby first sends `StandbyEnded` before itself | Accepted |
| [0035](0035-the-media-player-features-follow-what-the-apple-tv-reports.md) | The media player features follow what the Apple TV reports | Accepted; part superseded by [0039](0039-the-search-features-follow-the-apple-music-developer-token.md); supersedes part of [0032](0032-mute-toggle-presses-the-mute-key-when-the-apple-tv-cannot-set-mute.md), [0033](0033-shuffle-and-repeat-that-the-app-does-not-list-answer-ok.md) |
| [0036](0036-the-airplay-password-is-stored-with-the-device.md) | The AirPlay password is stored with the device, and a missing one is not an error state | Accepted; supersedes part of [0006](0006-companion-connects-first-and-mrp-joins-after.md) |
| [0037](0037-home-only-access-is-not-an-error-state.md) | An Apple TV that allows only its home is not an error state, and the setup trusts the search value | Accepted; supersedes part of [0006](0006-companion-connects-first-and-mrp-joins-after.md) |
| [0038](0038-siri-has-no-protocol-setting.md) | Siri has no protocol setting | Accepted; supersedes part of [0013](0013-siri-uses-companion-mrp-is-a-fallback.md) |
| [0039](0039-the-search-features-follow-the-apple-music-developer-token.md) | The search features follow the Apple Music developer token | Accepted; supersedes part of [0035](0035-the-media-player-features-follow-what-the-apple-tv-reports.md) |
