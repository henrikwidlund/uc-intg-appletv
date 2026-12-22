# Spec Delta

## MODIFIED Requirements

### Requirement: UC_PRESS_AND_HOLD is read once at the start
The driver SHALL read `UC_PRESS_AND_HOLD` once at the start; a later change of the variable has no
effect until the driver starts again. The values that turn press-and-hold on have their own rule
(see `press-and-hold`). When it is on, the driver SHALL log
`Press-and-hold is on (UC_PRESS_AND_HOLD)`.

#### Scenario: Press-and-hold is on
- **WHEN** the driver starts with a value of `UC_PRESS_AND_HOLD` that turns press-and-hold on
- **THEN** the log has `Press-and-hold is on (UC_PRESS_AND_HOLD)`
