# Spec Delta

## MODIFIED Requirements

### Requirement: A network that is not ready is tried again every 50 ms
When a connect fails because the network is not ready or has no route to the Apple TV, for example
right after the Remote left standby, the driver SHALL try again every 50 ms, for up to 3 s from the
first such failure, and keep the status connecting during these tries. After the 3 s the driver
SHALL log the warning `[<name>] connect failed: <error>` once, log `[<name>] network not ready` at
debug level, and use the normal wait.

#### Scenario: Wi-Fi comes up after 400 ms
- **WHEN** the network of the Remote is ready 400 ms after it left standby
- **THEN** a connect within about 50 ms after that works, and the status stayed connecting

#### Scenario: The network stays down
- **WHEN** a connect still fails because the network is not ready 3 s after the first such failure
- **THEN** the log has one warning for that connect, `[<name>] connect failed: <error>`
