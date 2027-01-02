# ADR 0027 — How the MusicKit developer token reaches the driver

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Proposed, not decided: two options. Accept with ADR 0026.                |
| **Updated**    | 2027-01-01: the proof of concept uses only the setting of rule 6.        |
| **Supersedes** | — (none)                                                                 |
| **Date**       | 2026-12-21                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | ADR 0020, ADR 0026                                                       |

## Context

Each Apple Music REST API call of ADR 0026 needs a developer token. The developer token is an ES256
JWT, signed with a MusicKit private key (a `.p8` file). The key needs a paid Apple Developer
Program membership of the driver author. Users need no membership, only an Apple Music
subscription. A token is valid for at most 6 months.

Apple does not treat the signed token as a secret: MusicKit JS web apps put it in the source of
public pages. But all users of the driver would share it. Anyone who copies it can use the rate
limit of all users, and abuse can make Apple revoke the key. The release files (ADR 0020) are
public downloads.

The MusicKit JS sign-in of ADR 0026 needs the developer token in the browser page
(`MusicKit.configure` before `authorize()`). So, with both options below, anyone who opens the
sign-in page can read the token. On a plain `http` page, a device that listens on the local network
during the sign-in can read it too.

Apple's model accepts this. The developer token only identifies the developer account and its key.
It gives no access to the library or account of any user. The risk of a copied token is use of the shared rate limit, and
abuse that makes Apple revoke the key. The secret that must be kept is the `.p8` private key.

Music Assistant (Home Assistant) offers Apple Music with option B. Its source says that the
obfuscation of its bundled tokens is not a security boundary, and that it changes them when they
are abused. Its official builds get the tokens from a private repository at build time.

The developer token carries the Team ID of the Apple Developer account that owns the key. Anyone
who decodes the token can read it. The Team ID is not a name, but it links the token to that
account. If another organization, for example Unfolded
Circle, wants to use this driver themselves, it may want to sign with its own key, so that the name
of the driver author is not linked to its product. ADR 0026, open question 8, checks what Apple's
sign-in page shows.

## Rules for both options

1. The `.p8` private key stays with the driver author (in option B also as a CI secret). It is
   never in the repository, never in a release file and never on a Remote.
2. The developer token is not in the source code.
3. The token is never in a log, a debug text, the setup backup or an entity attribute, except the
   trace of `tungstenite`, which shows each setup message (capability `logging-and-diagnostics`).
4. A new token reaches users at least every 6 months, with a margin before the old one ends.
5. The key and the token can change to another Apple Developer account without a change in the
   code.
6. A configuration setting lets forks and own builds use their own token. A token that a user
   enters is stored outside the setup backup. After a restore, the user enters it again.

## Proof of concept

On 2027-01-01 the maintainer chose to build the first version with rule 6 only: the user enters
the developer token in the setup. The driver stores it in `apple_music.json` in the config folder,
outside `config.json`, so it is not in the setup backup. The first version has no bundled token
and no secure store. Options A and B stay open for a release that ships a token.

## Options (not decided)

The maintainer first chose option A. On 2026-12-21 the maintainer chose to keep both options open
until a decision.

**A. Secure store on the Remote.** The token is not in any release file. It is put in a secure
store on the Remote by a separate way. The driver binary reads it at runtime and gives it out only
to the sign-in page that it serves during setup (ADR 0026).

- Pros: the token is not in public files. Every user can still copy it from the sign-in page, so A
  makes a public leak less likely, but does not stop it.
- Cons: the Remote has a secure store, but the UC platform does not offer it to third-party
  drivers. So option A needs Unfolded Circle to open the store, or another store. Also open: who
  fills it and how, how a new token reaches each Remote, and how a driver in Docker or on a
  computer gets the token. The sign-in page should give out the token only while a
  sign-in runs. A token service open to any caller makes the token public, as in option B.

**B. Obfuscated token in the official release files.** CI signs the token and adds it, lightly
obfuscated, to the official release files: the install archive, the binaries and the Docker image.
Builds without it ask for a token in the setup.

- Pros: works for every kind of install. No new way to deliver the token. A release renews it.
  Music Assistant shows that it works.
- Cons: anyone can take the token from a release file. Abuse can make Apple revoke the key, and
  then browse fails for every user until a new release. Each release stops browse at most 6 months
  after its build, so users must update. A release only for a new token still needs a CHANGELOG
  entry (ADR 0020).

Alternatives rejected:

- **Ship the private key and sign on the Remote.** Anyone can take the key from the package.

## Consequences

For both options:

- All users share the rate limit of one token. Apple does not publish the limit. Above it, Apple
  answers `429 Too Many Requests` for a short time, for all users.
- A missed renewal breaks library browse for every user when the token ends.
- The paid membership must be kept.
- Anyone who opens the sign-in page, or has full access to their own Remote, can read the token.
