# Tasks

## 1. Warn on a value that is not known

- [x] 1.1 In `src/configuration.rs`, let `env_switch` return `Option<bool>`, add `read_press_and_hold` and `unknown_switch`, and use them in `Settings::from_env`
- [x] 1.2 Tests: update `env_switch_is_on_for_1_and_true_only`; add `the_warning_for_an_unknown_switch_value_names_it`
- [x] 1.3 No remote-sim test: the variable is read at the start, before a Remote connects

## 2. Records

- [x] 2.1 Add a sentence to `README.md`: a value that is not known keeps press-and-hold off and logs a warning
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `driver-runtime` delta (one ADDED requirement) and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`
