# Spec Delta

## ADDED Requirements

### Requirement: A value of UC_PRESS_AND_HOLD that is not known is logged
At the start, for a value of `UC_PRESS_AND_HOLD` other than `1`, `true`, `0`, `false` or an empty
value, the driver SHALL log a warning with the variable, the value and the values to use.
Press-and-hold SHALL stay off for it. A variable that is not set, or that has one of these values,
SHALL give no warning.

#### Scenario: A value that is not known
- **WHEN** the driver starts with `UC_PRESS_AND_HOLD` set to `yes`
- **THEN** the log has the warning
  `UC_PRESS_AND_HOLD="yes" is not known: it stays off. Use 1 or true for on, 0 or false for off`
- **AND** press-and-hold is off

#### Scenario: A value that is off
- **WHEN** the driver starts with `UC_PRESS_AND_HOLD` not set, empty, `0` or `false`
- **THEN** the log has no warning for the variable
