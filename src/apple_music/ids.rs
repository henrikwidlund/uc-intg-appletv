// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The media ids of Apple Music: parse and format.
//!
//! | Id                      | Item                                                    |
//! | ----------------------- | ------------------------------------------------------- |
//! | `am:`                   | the `Apple Music` directory                             |
//! | `am:lib/<folder>`       | a folder of the library, see [`LibraryFolder`]          |
//! | `am:top/<folder>`       | a chart of the catalog, see [`TopFolder`]               |
//! | `am:<kind>:<id>`        | an album, a playlist, an artist or a song, see [`Kind`] |
//! | `am:<kind>:<id>/<song>` | a song of an album or a playlist, by its catalog id     |
//! | `am:signin`             | the item `Sign in to Apple Music again`                 |
//!
//! An id has at most [`MAX_CHARS`] characters. Each id part starts with an ASCII letter or
//! digit and has only ASCII letters, digits, `.`, `_` and `-`, so that it cannot change the path
//! of a URL. A song id is a catalog id of digits.

use std::fmt;
use strum::VariantArray;

/// The start of each Apple Music media id.
pub const PREFIX: &str = "am:";
/// The most characters of a media id.
pub const MAX_CHARS: usize = 255;
/// The id of the item `Sign in to Apple Music again`.
const SIGN_IN: &str = "signin";
/// The start of the id of a library folder, after [`PREFIX`].
const LIBRARY: &str = "lib/";
/// The start of the id of a chart, after [`PREFIX`].
const TOP: &str = "top/";
/// The starts of the ids of library resources. Any other id is a catalog id.
const LIBRARY_IDS: [&str; 4] = ["l.", "p.", "i.", "r."];

/// The kind of an Apple Music item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::VariantArray)]
pub enum Kind {
    Song,
    Album,
    Artist,
    Playlist,
}

impl Kind {
    /// The name in a media id.
    pub const fn id_name(self) -> &'static str {
        match self {
            Self::Song => "song",
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Playlist => "playlist",
        }
    }

    /// The resource type of the Apple Music API, without the `library-` prefix.
    pub const fn resource(self) -> &'static str {
        match self {
            Self::Song => "songs",
            Self::Album => "albums",
            Self::Artist => "artists",
            Self::Playlist => "playlists",
        }
    }

    /// The kind of the resource type `resource`, with or without the `library-` prefix.
    pub fn of_resource(resource: &str) -> Option<Self> {
        let resource = resource.strip_prefix("library-").unwrap_or(resource);
        Self::VARIANTS
            .iter()
            .copied()
            .find(|k| k.resource() == resource)
    }

    /// The media class, which is also the media type.
    pub const fn media_class(self) -> &'static str {
        match self {
            Self::Song => "track",
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Playlist => "playlist",
        }
    }

    fn from_id_name(name: &str) -> Option<Self> {
        Self::VARIANTS.iter().copied().find(|k| k.id_name() == name)
    }
}

/// A folder of the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum LibraryFolder {
    Playlists,
    Albums,
    Artists,
    Songs,
    /// Recently added.
    Added,
    /// Recently played.
    Played,
}

impl LibraryFolder {
    /// The name in a media id.
    pub const fn id_name(self) -> &'static str {
        match self {
            Self::Playlists => "playlists",
            Self::Albums => "albums",
            Self::Artists => "artists",
            Self::Songs => "songs",
            Self::Added => "added",
            Self::Played => "played",
        }
    }

    /// The title on the Remote.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Playlists => "Playlists",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::Songs => "Songs",
            Self::Added => "Recently added",
            Self::Played => "Recently played",
        }
    }

    /// The kind of the items of the folder. `None` for the two recent folders, which hold
    /// several kinds.
    pub const fn kind(self) -> Option<Kind> {
        match self {
            Self::Playlists => Some(Kind::Playlist),
            Self::Albums => Some(Kind::Album),
            Self::Artists => Some(Kind::Artist),
            Self::Songs => Some(Kind::Song),
            Self::Added | Self::Played => None,
        }
    }
}

/// A chart of the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum TopFolder {
    Playlists,
    Albums,
    Songs,
}

impl TopFolder {
    /// The name in a media id.
    pub const fn id_name(self) -> &'static str {
        self.kind().resource()
    }

    /// The title on the Remote.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Playlists => "Top playlists",
            Self::Albums => "Top albums",
            Self::Songs => "Top songs",
        }
    }

    /// The kind of the items of the chart.
    pub const fn kind(self) -> Kind {
        match self {
            Self::Playlists => Kind::Playlist,
            Self::Albums => Kind::Album,
            Self::Songs => Kind::Song,
        }
    }
}

/// A folder of the `Apple Music` directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    Library(LibraryFolder),
    Top(TopFolder),
}

impl Folder {
    /// The title on the Remote.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Library(f) => f.title(),
            Self::Top(f) => f.title(),
        }
    }

    /// The kind of the items of the folder. `None` for a folder of several kinds.
    pub const fn kind(self) -> Option<Kind> {
        match self {
            Self::Library(f) => f.kind(),
            Self::Top(f) => Some(f.kind()),
        }
    }

    /// The media class, which is also the media type: the class of what the folder holds,
    /// `directory` for a folder of several kinds.
    pub const fn media_class(self) -> &'static str {
        match self.kind() {
            Some(kind) => kind.media_class(),
            None => "directory",
        }
    }

    /// The media type: the class of what the folder holds, `music` for a folder of several
    /// kinds.
    pub const fn media_type(self) -> &'static str {
        match self.kind() {
            Some(kind) => kind.media_class(),
            None => "music",
        }
    }

    /// The folder needs a Music User Token.
    pub const fn is_library(self) -> bool {
        matches!(self, Self::Library(_))
    }
}

/// An Apple Music media id. [`MediaId::parse`] reads one, and `Display` writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaId<'a> {
    /// `am:`, the `Apple Music` directory.
    Root,
    Folder(Folder),
    /// An album, a playlist, an artist or a song. The id of a song is a catalog id of digits.
    Item {
        kind: Kind,
        id: &'a str,
    },
    /// A song of an album or a playlist, by its catalog id.
    SongOf {
        kind: Kind,
        id: &'a str,
        song: &'a str,
    },
    /// `am:signin`, the item `Sign in to Apple Music again`.
    SignIn,
}

impl<'a> MediaId<'a> {
    /// The id of `text`. `None` for a text that is not an Apple Music id that the driver can
    /// read, see the module docs.
    pub fn parse(text: &'a str) -> Option<Self> {
        let rest = text.strip_prefix(PREFIX)?;
        // Only ASCII passes the checks below: each character is one byte.
        if text.len() > MAX_CHARS {
            return None;
        }
        if rest.is_empty() {
            return Some(Self::Root);
        }
        if rest == SIGN_IN {
            return Some(Self::SignIn);
        }
        if let Some(name) = rest.strip_prefix(LIBRARY) {
            return LibraryFolder::VARIANTS
                .iter()
                .find(|f| f.id_name() == name)
                .map(|f| Self::Folder(Folder::Library(*f)));
        }
        if let Some(name) = rest.strip_prefix(TOP) {
            return TopFolder::VARIANTS
                .iter()
                .find(|f| f.id_name() == name)
                .map(|f| Self::Folder(Folder::Top(*f)));
        }
        let (kind, rest) = rest.split_once(':')?;
        let kind = Kind::from_id_name(kind)?;
        let (id, song) = match rest.split_once('/') {
            Some((id, song)) => (id, Some(song)),
            None => (rest, None),
        };
        if !is_id_part(id) {
            return None;
        }
        match (kind, song) {
            (Kind::Song, None) => is_catalog_song(id).then_some(Self::Item { kind, id }),
            (Kind::Artist | Kind::Album | Kind::Playlist, None) => Some(Self::Item { kind, id }),
            (Kind::Album | Kind::Playlist, Some(song)) => {
                is_catalog_song(song).then_some(Self::SongOf { kind, id, song })
            }
            (Kind::Song | Kind::Artist, Some(_)) => None,
        }
    }

    /// The id of the catalog song to play, if this id names one.
    pub const fn song(self) -> Option<&'a str> {
        match self {
            Self::Item {
                kind: Kind::Song,
                id,
            }
            | Self::SongOf { song: id, .. } => Some(id),
            _ => None,
        }
    }
}

impl fmt::Display for MediaId<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(PREFIX)?;
        match self {
            Self::Root => Ok(()),
            Self::Folder(Folder::Library(folder)) => write!(f, "{LIBRARY}{}", folder.id_name()),
            Self::Folder(Folder::Top(folder)) => write!(f, "{TOP}{}", folder.id_name()),
            Self::Item { kind, id } => write!(f, "{}:{id}", kind.id_name()),
            Self::SongOf { kind, id, song } => write!(f, "{}:{id}/{song}", kind.id_name()),
            Self::SignIn => f.write_str(SIGN_IN),
        }
    }
}

/// Returns `true` for an id part: it starts with an ASCII letter or digit and has only ASCII
/// letters, digits, `.`, `_` and `-`.
pub fn is_id_part(part: &str) -> bool {
    let mut bytes = part.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Returns `true` for a catalog id of a song: ASCII digits only.
pub fn is_catalog_song(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

/// Returns `true` for the id of a library resource: it starts with `l.`, `p.`, `i.` or `r.`.
/// Any other id is a catalog id.
pub fn is_library(id: &str) -> bool {
    LIBRARY_IDS.iter().any(|start| id.starts_with(start))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each id that the driver makes, with what it parses to.
    fn every_kind() -> Vec<(&'static str, MediaId<'static>)> {
        let mut ids = vec![("am:", MediaId::Root), ("am:signin", MediaId::SignIn)];
        for (text, folder) in [
            ("am:lib/playlists", LibraryFolder::Playlists),
            ("am:lib/albums", LibraryFolder::Albums),
            ("am:lib/artists", LibraryFolder::Artists),
            ("am:lib/songs", LibraryFolder::Songs),
            ("am:lib/added", LibraryFolder::Added),
            ("am:lib/played", LibraryFolder::Played),
        ] {
            ids.push((text, MediaId::Folder(Folder::Library(folder))));
        }
        for (text, folder) in [
            ("am:top/playlists", TopFolder::Playlists),
            ("am:top/albums", TopFolder::Albums),
            ("am:top/songs", TopFolder::Songs),
        ] {
            ids.push((text, MediaId::Folder(Folder::Top(folder))));
        }
        for (text, kind, id) in [
            ("am:song:1440857781", Kind::Song, "1440857781"),
            ("am:album:1440857708", Kind::Album, "1440857708"),
            ("am:album:l.AbC-12_x", Kind::Album, "l.AbC-12_x"),
            ("am:artist:136975", Kind::Artist, "136975"),
            ("am:artist:r.Xy", Kind::Artist, "r.Xy"),
            (
                "am:playlist:pl.f4d106fed2bd41149aaacabb233eb5eb",
                Kind::Playlist,
                "pl.f4d106fed2bd41149aaacabb233eb5eb",
            ),
            ("am:playlist:p.ZOAXxo4F", Kind::Playlist, "p.ZOAXxo4F"),
        ] {
            ids.push((text, MediaId::Item { kind, id }));
        }
        ids
    }

    #[test]
    fn every_kind_parses_and_formats() {
        for (text, id) in every_kind() {
            assert_eq!(Some(id), MediaId::parse(text), "{text}");
            assert_eq!(text, id.to_string(), "{text}");
        }
    }

    #[test]
    fn a_song_in_a_container() {
        let id = MediaId::parse("am:album:l.AbC/1440857781").expect("id");
        assert_eq!(
            MediaId::SongOf {
                kind: Kind::Album,
                id: "l.AbC",
                song: "1440857781"
            },
            id
        );
        assert_eq!(Some("1440857781"), id.song());
        assert_eq!("am:album:l.AbC/1440857781", id.to_string());
        let id = MediaId::parse("am:playlist:pl.abc/7").expect("id");
        assert_eq!(Some("7"), id.song());
        assert_eq!(
            Some("5"),
            MediaId::parse("am:song:5").and_then(MediaId::song)
        );
        assert_eq!(None, MediaId::parse("am:album:5").and_then(MediaId::song));
    }

    #[test]
    fn broken_ids() {
        for text in [
            "",
            "am",
            "AM:",
            "am:album",
            "am:album:",
            "am:album:/1",
            "am:album:1/",
            "am:album:1/2/3",
            "am:album:1/i.abc",
            "am:song:i.abc",
            "am:song:12a",
            "am:song:1/2",
            "am:artist:1/2",
            "am:station:1",
            "am:lib/",
            "am:lib/radio",
            "am:top/artists",
            "am:top/",
            "am:signin/",
            "am:Signin",
            "am:album:a b",
            "am:album:a%2F",
            "am:album:é",
            "am:album:a\nb",
            "am::1",
            "am:album:1:2",
            "app:am:album:1",
            " am:",
        ] {
            assert_eq!(None, MediaId::parse(text), "{text:?}");
        }
    }

    /// An id part `.`, `..` or with `-` first cannot change a URL path.
    #[test]
    fn dot_parts_and_dash_first_are_refused() {
        for part in [".", "..", "-1", ".abc", "_a", "-"] {
            assert!(!is_id_part(part), "{part}");
            let text = format!("am:album:{part}");
            assert_eq!(None, MediaId::parse(&text), "{text}");
            let text = format!("am:album:1/{part}");
            assert_eq!(None, MediaId::parse(&text), "{text}");
        }
        assert!(is_id_part("a..b"));
        assert!(is_id_part("1-2_3.4"));
    }

    #[test]
    fn length_limit() {
        let longest = format!("am:album:{}", "1".repeat(MAX_CHARS - "am:album:".len()));
        assert_eq!(MAX_CHARS, longest.len());
        assert!(MediaId::parse(&longest).is_some());
        let longer = format!("{longest}1");
        assert_eq!(None, MediaId::parse(&longer));
    }

    #[test]
    fn library_and_catalog_ids() {
        for id in ["l.abc", "p.abc", "i.abc", "r.abc"] {
            assert!(is_library(id), "{id}");
        }
        for id in ["pl.abc", "1440857708", "lx", "p", "L.abc"] {
            assert!(!is_library(id), "{id}");
        }
    }

    #[test]
    fn classes_and_types() {
        let top = |f| Folder::Top(f);
        let lib = |f| Folder::Library(f);
        for (folder, class, media_type) in [
            (lib(LibraryFolder::Playlists), "playlist", "playlist"),
            (lib(LibraryFolder::Albums), "album", "album"),
            (lib(LibraryFolder::Artists), "artist", "artist"),
            (lib(LibraryFolder::Songs), "track", "track"),
            (lib(LibraryFolder::Added), "directory", "music"),
            (lib(LibraryFolder::Played), "directory", "music"),
            (top(TopFolder::Playlists), "playlist", "playlist"),
            (top(TopFolder::Albums), "album", "album"),
            (top(TopFolder::Songs), "track", "track"),
        ] {
            assert_eq!(class, folder.media_class(), "{folder:?}");
            assert_eq!(media_type, folder.media_type(), "{folder:?}");
        }
        assert!(lib(LibraryFolder::Added).is_library());
        assert!(!top(TopFolder::Songs).is_library());
    }

    #[test]
    fn resource_kinds() {
        for (resource, kind) in [
            ("songs", Some(Kind::Song)),
            ("library-songs", Some(Kind::Song)),
            ("albums", Some(Kind::Album)),
            ("library-albums", Some(Kind::Album)),
            ("artists", Some(Kind::Artist)),
            ("library-artists", Some(Kind::Artist)),
            ("playlists", Some(Kind::Playlist)),
            ("library-playlists", Some(Kind::Playlist)),
            ("music-videos", None),
            ("library-music-videos", None),
            ("stations", None),
            ("library-", None),
            ("", None),
        ] {
            assert_eq!(kind, Kind::of_resource(resource), "{resource}");
        }
    }

    #[allow(
        unused_qualifications,
        reason = "the `#[proptest]` macro writes full paths that the lint finds not needed"
    )]
    mod props {
        use super::super::*;
        use proptest::prelude::*;
        use test_strategy::proptest;

        /// An id part that passes [`is_id_part`].
        fn id_part() -> impl Strategy<Value = String> {
            "[A-Za-z0-9][A-Za-z0-9._-]{0,40}"
        }

        /// A catalog id of a song.
        fn song() -> impl Strategy<Value = String> {
            "[0-9]{1,15}"
        }

        /// The text of an id that the driver makes.
        fn valid_id() -> impl Strategy<Value = String> {
            let container = prop::sample::select(vec![Kind::Album, Kind::Playlist]);
            let any_kind = prop::sample::select(vec![Kind::Album, Kind::Playlist, Kind::Artist]);
            prop_oneof![
                Just("am:".to_owned()),
                Just("am:signin".to_owned()),
                prop::sample::select(LibraryFolder::VARIANTS)
                    .prop_map(|f| MediaId::Folder(Folder::Library(f)).to_string()),
                prop::sample::select(TopFolder::VARIANTS)
                    .prop_map(|f| MediaId::Folder(Folder::Top(f)).to_string()),
                song().prop_map(|id| format!("am:song:{id}")),
                (any_kind, id_part()).prop_map(|(k, id)| format!("am:{}:{id}", k.id_name())),
                (container, id_part(), song())
                    .prop_map(|(k, id, s)| format!("am:{}:{id}/{s}", k.id_name())),
            ]
        }

        /// Any text, and texts that look like ids.
        fn any_text() -> impl Strategy<Value = String> {
            prop_oneof![
                any::<String>(),
                "am:[a-z/:.0-9-]{0,20}",
                "am:(album|playlist|song|artist):[ -~]{0,20}",
                valid_id(),
            ]
        }

        #[proptest]
        fn parse_never_panics(#[strategy(any_text())] text: String) {
            if let Some(id) = MediaId::parse(&text) {
                // An id that parses is written back as the same text.
                prop_assert_eq!(&text, &id.to_string());
            }
        }

        #[proptest]
        fn format_then_parse_gives_the_same_id(#[strategy(valid_id())] text: String) {
            let id = MediaId::parse(&text);
            prop_assert!(id.is_some(), "{}", text);
            let formatted = id.map_or_default(|id| id.to_string());
            prop_assert_eq!(id, MediaId::parse(&formatted));
        }
    }
}
