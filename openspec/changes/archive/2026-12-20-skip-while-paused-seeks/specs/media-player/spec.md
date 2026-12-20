# Spec Delta

## ADDED Requirements

### Requirement: A skip while paused moves the position
While the item is paused, its position is known, MRP is open and the app lists the seek
command, `SKIP_FORWARD` and `SKIP_BACKWARD` SHALL move the position by the skip interval of the
app with a seek, at least to 0 and at most to a known length, unless ratv keeps the app on the
skip. A skip shortly after the last seek SHALL build on its target while the reported position
has not moved away. Otherwise the skip SHALL be sent as a skip. The app can start playback.

#### Scenario: Skip while paused
- **GIVEN** a paused video at 30 s with a skip interval of 10 s
- **WHEN** the Remote sends `SKIP_FORWARD`
- **THEN** the position moves to 40 s

#### Scenario: Held skip while paused
- **GIVEN** a paused video at 30 s with a skip interval of 10 s
- **WHEN** the Remote sends `SKIP_FORWARD` three times, each before the position of the last one
  shows
- **THEN** the position moves to 60 s

#### Scenario: Skip back near the start
- **GIVEN** a paused video at 5 s with a skip interval of 10 s
- **WHEN** the Remote sends `SKIP_BACKWARD`
- **THEN** the position moves to 0 s

#### Scenario: Skip while playing
- **GIVEN** a video that plays
- **WHEN** the Remote sends `SKIP_FORWARD`
- **THEN** the driver sends a skip, as the requirement "Skip commands use the interval of the
  app" says
