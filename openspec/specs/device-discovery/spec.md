# device-discovery Specification

## Purpose

Finds the Apple TVs that the driver can control on the network, for the setup and for a
configured device that must be found again, also when only an IP address reaches it.

## Requirements

### Requirement: The search lists only Apple TV HD and Apple TV 4K
A search without an address SHALL be a multicast mDNS scan of 3 s. It SHALL list only
devices that report a model `AppleTV<major>,<minor>` with a major number of 5 or more (Apple TV
HD and all Apple TV 4K) and that have an identifier. Older models and devices that report no
model SHALL NOT be listed.

#### Scenario: An Apple TV 4K and a HomePod
- **WHEN** the network has an Apple TV with the model `AppleTV11,1` and a HomePod with the model `AudioAccessory5,1`
- **THEN** the search lists only the Apple TV

#### Scenario: An Apple TV 3
- **WHEN** the network has an Apple TV with the model `AppleTV3,2`
- **THEN** the search does not list it

### Requirement: A search with an address asks that host first
A search with an IP address SHALL first ask that host directly, for up to 3 s. When the
host gives no answer, the driver SHALL log `no answer from <address>, scanning the network` and
run the multicast scan until a device with that address has answered with its Companion and
AirPlay services, at most 3 s, and SHALL list only devices with that address.

#### Scenario: An Apple TV in another network
- **WHEN** the user enters the address of an Apple TV in another VLAN and unicast to it is blocked but mDNS is forwarded
- **THEN** the multicast scan finds the Apple TV with that address and lists only it

### Requirement: Each found Apple TV gets one address to store
For each found Apple TV the driver SHALL pick the address to store: the entered address if it is
an IPv4 address of that Apple TV, else its first IPv4 address, else its first IPv6 address that
is not link-local. An Apple TV with only link-local IPv6 addresses SHALL have no stored address.
The choice page SHALL show each Apple TV as `<name> (<address>)`, or only the name without an
address.

#### Scenario: An Apple TV with IPv4 and IPv6
- **WHEN** a found Apple TV named Living Room has the addresses `fe80::1` and `192.0.2.10`
- **THEN** the choice page shows `Living Room (192.0.2.10)`

### Requirement: A found Apple TV of a configured device has the key of that device
A found Apple TV that belongs to a configured device SHALL be offered with the key of that
device: the device with the same pairing identifier, else the device with the smallest key that
has one of its identifiers. Adding a device SHALL leave out such Apple TVs. When a network search
of an add finds only one such Apple TV, the page `No new device found` SHALL say
`<name> is already set up.` A first setup and a reset SHALL list all found Apple TVs.

#### Scenario: Add with one configured Apple TV
- **WHEN** the user adds a device and the network search finds only the Apple TV of a configured
  device named Bedroom
- **THEN** the page `No new device found` says `Bedroom is already set up.`

#### Scenario: Reset
- **WHEN** the user resets the configuration and the search finds the Apple TV of a configured device
- **THEN** the choice page lists it

### Requirement: A configured Apple TV is found by its last address first
To find a configured Apple TV, the driver SHALL ask its last stored address for 2 s, and
then, when it does not answer there with one of the identifiers of the device, log
`[<name>] not found at <address>, scanning the network` and run the multicast scan until the Apple
TV has answered with its Companion and AirPlay services, at most 3 s.

#### Scenario: The Apple TV got a new address
- **WHEN** the driver looks for a configured Apple TV that does not answer at its stored address
- **THEN** it logs `[<name>] not found at <address>, scanning the network` and finds the Apple TV by its identifiers
