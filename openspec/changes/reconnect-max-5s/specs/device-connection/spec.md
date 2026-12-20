# Spec Delta

## MODIFIED Requirements

### Requirement: The wait between failed connects grows
After a failed connect, the driver SHALL connect again after a wait of 0.5 s, doubled for each
further failed try, at most 5 s, shortened at random by up to a fifth. The wait SHALL count from
the start of the failed connect, or from the end of a connection that was not stable, and SHALL be
at least 50 ms. The wait SHALL run only while the device is wanted.

#### Scenario: Three failed connects in a row
- **WHEN** three connects in a row fail at once
- **THEN** the waits before the next connects are at most 0.5 s, 1 s and 2 s

#### Scenario: Many failed connects in a row
- **WHEN** ten connects in a row fail at once
- **THEN** the wait before the next connect is at most 5 s
