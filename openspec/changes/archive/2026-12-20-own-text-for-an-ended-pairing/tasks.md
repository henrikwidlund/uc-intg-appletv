# Tasks

## 1. Own text for an ended pairing

- [x] 1.1 In `src/setup/mod.rs`, add the text `ENDED` to `error_texts` and map an error that `ratv::Error::is_closed` accepts to `OTHER` with it in `setup_error`; verify with `setup_errors_have_kind_and_text` in `src/setup/tests.rs` (`Closed` and `Disconnected`, each also as the cause of a pairing step), which fails without the fix
- [x] 1.2 No remote-sim test: the driver cannot make the Apple TV close a pairing on demand

## 2. Records

- [x] 2.1 Add the `CHANGELOG.md` entry
- [x] 2.2 Write the `setup-flow` delta and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`

## Workflow follow-up

- Archived after commit `62e9c03` on `main`; no pull request implements it.
