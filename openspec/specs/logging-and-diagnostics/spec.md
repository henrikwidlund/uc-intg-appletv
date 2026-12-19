# logging-and-diagnostics Specification

## Purpose

Gives users and developers a log that helps to find errors, on a terminal and in the journal of
the Remote, with a level that the user can raise from the setup, and that never shows secrets.

## Requirements

### Requirement: The log goes to the standard output
The driver SHALL write its log to the standard output. Outside the journal, each line SHALL have
the layout `<UTC time> <level> <spans>: <target>: <message> <fields>`, without the
`<spans>: ` part when the line has no span.

#### Scenario: Started in a terminal
- **WHEN** the driver connects to an Apple TV while it runs in a terminal
- **THEN** the line has the time in UTC, `INFO`, the target `uc_intg_appletv::device::actor::connect` and the message

### Requirement: Lines for the journal have a priority prefix
When `JOURNAL_STREAM` is set and not empty, each line SHALL start with a priority prefix, `<3>`
for error, `<4>` for warn, `<5>` for info, `<6>` for debug and trace, and SHALL have no time and
no level name. Each line break or NUL character in a message, its fields or its spans SHALL
become a space, so that a message stays one entry.

#### Scenario: A debug line on the Remote
- **WHEN** the driver writes a debug line on the Remote
- **THEN** the line starts with `<6>` and the log export of the Remote has it

#### Scenario: A message with a line break
- **WHEN** a logged message has a line break while `JOURNAL_STREAM` is set
- **THEN** the journal has one entry, with a space in place of the line break

### Requirement: The log level follows a fixed order
The log level SHALL be the level chosen in the setup, else the level in `RUST_LOG`, else
`UC_LOG_LEVEL` (`trace`, `debug`, `info`, `warn` or `error`), else info. An empty variable SHALL
count as not set. A `RUST_LOG` with a part that is not valid SHALL be ignored with a warning.
Levels that `RUST_LOG` sets for other targets SHALL stay when a level is chosen.

#### Scenario: A chosen level over the variables
- **WHEN** `Debug for this driver only` is chosen in the setup and the Remote starts the driver
  with `UC_LOG_LEVEL=info`
- **THEN** the driver logs at debug

#### Scenario: A RUST_LOG that cannot be read
- **WHEN** the driver starts with `RUST_LOG=info,ratv=loud`
- **THEN** it logs a warning and uses `UC_LOG_LEVEL` or info

### Requirement: mDNS lines below info need RUST_LOG
Lines of the mDNS crate below info SHALL be logged only when `RUST_LOG` has a level for
`mdns_sd`, whatever the level of the driver.

#### Scenario: Debug for the whole log
- **WHEN** the level debug is chosen for the whole log and `RUST_LOG` is not set
- **THEN** the driver logs its own debug lines and no debug lines of `mdns_sd`

### Requirement: The setup offers the log level
The menu item `Change the log level` (see `setup-flow`) SHALL show a page that lists
`Default (<level>)`, `error`, `warn`, `info`, `debug`, `trace`, `Debug for this driver only` and
`Trace for this driver only`. The choice SHALL take effect at once and SHALL be kept in
`log_level.json` in the configuration folder until `Default (<level>)` is chosen. A
`log_level.json` that cannot be read SHALL be ignored with a warning.

#### Scenario: Debug for an error report
- **WHEN** the user chooses `Debug for this driver only`
- **THEN** the driver writes debug lines at once and after a restart

#### Scenario: A broken level file
- **WHEN** the driver starts with a `log_level.json` that cannot be read
- **THEN** it logs a warning and uses the default level

### Requirement: The driver's own targets are the driver, ratv and the library
The levels `Debug for this driver only` and `Trace for this driver only` SHALL cover the targets
of the driver, of each ratv crate and of the library, and no other target.

#### Scenario: A ratv crate
- **WHEN** `Debug for this driver only` is chosen
- **THEN** debug lines of `ratv::mrp` are written, and other crates stay at the default level

### Requirement: Device and setup spans start at debug level
Lines about an Apple TV SHALL carry the span `device{name=...}` and lines of the setup search
and pairing the span `setup`, but only while the driver logs at debug or trace level. A ratv
session SHALL have the span `session{...}` at every level. A connection SHALL keep the spans it
got when it connected.

#### Scenario: At info level
- **WHEN** the driver logs at info level and connects to an Apple TV
- **THEN** the connect line has no `device` span

### Requirement: Texts from the Remote are short and on one line
A text from the Remote in a log line (see `command-execution`) or an error answer SHALL be written
in quotes with at most 100 characters and control characters escaped, followed by `...` when it was
cut. An error text or message data that can hold such text SHALL be written with at most 300
characters, with control characters and the line separators U+2028 and U+2029 escaped, and `...`
when cut.

#### Scenario: A long unknown source name
- **WHEN** a Remote selects a source with a name of 500 characters with a line break in its first 100 characters
- **THEN** the answer has code 200, and the log line
  `[<name>] select_source not run: Bad request: Unknown source: "<cut>"...` shows at most 100
  characters of it, the line break as `\n`

### Requirement: Secrets are never logged
The driver SHALL NOT log pairing keys, PINs, credentials, account names or text input. Message
tracing with `UC_API_MSG_TRACING` (`all`, `in` or `out`) SHALL log the WebSocket messages at
debug level on the target `ucr_integration::msg`, with the PIN and the values of the setup text
fields, such as the backup, shown as `***`.

#### Scenario: Pairing with message tracing on
- **WHEN** the user enters the PIN while `UC_API_MSG_TRACING=all` and the debug level are on
- **THEN** the traced setup message shows `***` in place of the PIN

#### Scenario: Message tracing during a backup
- **WHEN** the user opens the backup page while message tracing is on at debug level
- **THEN** the traced message shows `***` in place of the device list

#### Scenario: Message tracing at info level
- **WHEN** `UC_API_MSG_TRACING=all` is set and the log level is info
- **THEN** no message is traced

### Requirement: Full protocol logs need a test build
Trace lines with the full Apple TV messages, and debug lines with the fields of MRP messages
during Siri, SHALL be written only by a build with the feature `sensitive-logs`. The feature
SHALL be off by default and SHALL NOT be used for a release.

#### Scenario: A release build at trace level
- **WHEN** a release build logs at trace level while text is typed on the Apple TV
- **THEN** the log does not contain the typed text
