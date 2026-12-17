// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Driver version from git. The `driver.json` of an install archive allows a version of at most
//! 20 characters, and all builds use the same rule. The lengths here are counted in bytes: a
//! version tag is ASCII, so each character is one byte. `build.rs` uses this file, and the tests
//! of the driver include it.

/// Longest version that the `driver.json` of an install archive allows. All lengths are counted
/// in bytes: a version with only ASCII characters has one byte for each character, and other
/// versions get a stricter limit.
pub const MAX_VERSION_LEN: usize = 20;

/// Mark of a build with changes that are not committed.
pub const DIRTY_MARK: &str = "+d";

/// Fewest hash characters in a version of a commit after a tag.
const MIN_HASH_LEN: usize = 4;

/// Makes the version from the output of `git describe --long --always`, without the leading `v`.
///
/// Same rule as the build of the Remote package after a tag: a commit after a tag gets
/// `<tag>g<hash>` for a pre-release tag and `<tag>-g<hash>` for a stable tag, with the hash cut to
/// fit. A tagged commit gets the tag. Output without a tag (only a hash) is cut to fit. A dirty
/// build gets [`DIRTY_MARK`] at the end, which takes the room of hash characters.
///
/// After a tag, the mark is left out when it does not fit with [`MIN_HASH_LEN`] hash characters.
/// On a tagged commit, it is left out when the version would be longer than [`MAX_VERSION_LEN`].
/// Returns an error when the version does not fit even without the mark.
pub fn fit_version(describe: &str, dirty: bool) -> Result<String, String> {
    let mark = if dirty { DIRTY_MARK } else { "" };
    let Some((tag, count, hash)) = split_describe(describe) else {
        let end = describe.floor_char_boundary(MAX_VERSION_LEN - mark.len());
        return Ok(format!("{}{mark}", &describe[..end]));
    };
    if count == 0 {
        check_length(tag)?;
        let mark = if tag.len() + mark.len() <= MAX_VERSION_LEN {
            mark
        } else {
            ""
        };
        return Ok(format!("{tag}{mark}"));
    }
    let sep = if tag.contains('-') { "" } else { "-" };
    let fixed = tag.len() + sep.len() + 1;
    let room = |mark: &str| MAX_VERSION_LEN.saturating_sub(fixed + mark.len());
    let mark = if room(mark) >= MIN_HASH_LEN { mark } else { "" };
    let room = room(mark);
    if room < MIN_HASH_LEN {
        return Err(format!(
            "tag v{tag} leaves fewer than {MIN_HASH_LEN} hash characters in a version of \
             {MAX_VERSION_LEN} bytes"
        ));
    }
    let hash = &hash[..hash.len().min(room)];
    Ok(format!("{tag}{sep}g{hash}{mark}"))
}

/// An error when `version` is empty or longer than [`MAX_VERSION_LEN`] bytes.
pub fn check_length(version: &str) -> Result<(), String> {
    if version.is_empty() {
        return Err("the version is empty".to_owned());
    }
    if version.len() > MAX_VERSION_LEN {
        return Err(format!(
            "version {version} is longer than {MAX_VERSION_LEN} bytes"
        ));
    }
    Ok(())
}

/// Splits `<tag>-<count>-g<hash>` into its parts. The tag can contain `-`.
fn split_describe(describe: &str) -> Option<(&str, u32, &str)> {
    let (rest, hash) = describe.rsplit_once("-g")?;
    let (tag, count) = rest.rsplit_once('-')?;
    let count = count.parse().ok()?;
    let hex = !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit());
    (hex && !tag.is_empty()).then_some((tag, count, hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_after_a_pre_release_tag_gets_the_cut_hash() {
        let version = fit_version("0.0.4-pre04-31-g7e804a1c", false).unwrap();
        assert_eq!(version, "0.0.4-pre04g7e804a1c");
        assert_eq!(version.len(), MAX_VERSION_LEN);
    }

    #[test]
    fn a_commit_after_a_stable_tag_gets_a_dash() {
        assert_eq!(
            fit_version("0.0.4-3-g7e804a1c9d0e", false).unwrap(),
            "0.0.4-g7e804a1c9d0e"
        );
    }

    #[test]
    fn the_dirty_mark_takes_the_room_of_hash_characters() {
        let version = fit_version("0.0.4-pre04-31-g7e804a1c", true).unwrap();
        assert_eq!(version, "0.0.4-pre04g7e804a+d");
        assert_eq!(version.len(), MAX_VERSION_LEN);
    }

    #[test]
    fn a_tag_with_g_after_a_dash_is_split_at_the_last_one() {
        assert_eq!(
            fit_version("1.0.0-gamma-3-gabc1234", false).unwrap(),
            "1.0.0-gammagabc1234"
        );
    }

    #[test]
    fn a_tagged_commit_gets_the_tag() {
        assert_eq!(
            fit_version("0.0.4-pre04-0-g7e804a1", false).unwrap(),
            "0.0.4-pre04"
        );
        assert_eq!(
            fit_version("0.0.4-pre04-0-g7e804a1", true).unwrap(),
            "0.0.4-pre04+d"
        );
    }

    #[test]
    fn a_hash_without_a_tag_is_cut_to_fit() {
        assert_eq!(fit_version("7e804a1", false).unwrap(), "7e804a1");
        assert_eq!(fit_version("7e804a1", true).unwrap(), "7e804a1+d");
        let long = "7e804a1c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a";
        assert_eq!(fit_version(long, false).unwrap(), "7e804a1c9d0e1f2a3b4c");
        assert_eq!(fit_version(long, true).unwrap(), "7e804a1c9d0e1f2a3b+d");
        // Bytes count: the cut is at the last full character that fits.
        let wide = "é".repeat(11);
        assert_eq!(fit_version(&wide, false).unwrap(), "é".repeat(10));
        assert_eq!(
            fit_version(&wide, true).unwrap(),
            format!("{}+d", "é".repeat(9))
        );
    }

    #[test]
    fn check_length_refuses_an_empty_version_and_more_than_20_bytes() {
        assert!(check_length("0.0.4-pre04g7e804a1c").is_ok());
        assert!(check_length("0.0.4-pre04g7e804a1c9").is_err());
        assert!(check_length("").is_err());
        // Bytes count, not characters: 20 characters in 22 bytes.
        assert!(check_length("0.0.4-préé04g7e804a1").is_err());
    }

    #[test]
    fn the_mark_is_left_out_when_too_few_hash_characters_fit() {
        // 15 + 1 ("g") leaves 4 hash characters, and the mark would leave 2.
        assert_eq!(
            fit_version("0.0.4-pre04-abc-2-g7e804a1", true).unwrap(),
            "0.0.4-pre04-abcg7e80"
        );
        assert_eq!(
            fit_version("0.0.4-pre04-abcdefgh-0-g7e804a1", true).unwrap(),
            "0.0.4-pre04-abcdefgh"
        );
    }

    #[test]
    fn a_tag_that_is_too_long_is_an_error() {
        assert!(fit_version("0.0.4-pre04-abcd-2-g7e804a1", false).is_err());
        assert!(fit_version("0.0.4-pre04-abcdefghi-0-g7e804a1", false).is_err());
    }

    /// Each version fits in 20 bytes, and a commit after a tag gives an error exactly when
    /// fewer than 4 hash characters fit. The mark is there exactly when it fits, and the hash
    /// takes all room that is left. Tags with and without `-` take both separators.
    #[test]
    fn every_fitted_version_has_at_most_20_bytes() {
        const HASH: &str = "0123456789abcdef";
        for tag_len in 1..=MAX_VERSION_LEN + 1 {
            for tag in ["1".repeat(tag_len), format!("1-{}", "1".repeat(tag_len))] {
                let sep = usize::from(!tag.contains('-'));
                for count in [0, 1, 1234] {
                    for dirty in [false, true] {
                        let describe = format!("{tag}-{count}-g{HASH}");
                        let result = fit_version(&describe, dirty);
                        if count == 0 {
                            assert_eq!(tag.len() <= MAX_VERSION_LEN, result.is_ok(), "{describe}");
                        } else {
                            let fits = tag.len() + sep + 1 + MIN_HASH_LEN <= MAX_VERSION_LEN;
                            assert_eq!(fits, result.is_ok(), "{describe}");
                        }
                        let Ok(version) = result else { continue };
                        assert!(version.len() <= MAX_VERSION_LEN, "{describe}: {version}");
                        let fixed = if count == 0 {
                            tag.len()
                        } else {
                            tag.len() + sep + 1
                        };
                        let need = if count == 0 { 0 } else { MIN_HASH_LEN };
                        let marked = dirty && fixed + need + DIRTY_MARK.len() <= MAX_VERSION_LEN;
                        assert_eq!(
                            marked,
                            version.ends_with(DIRTY_MARK),
                            "{describe}: {version}"
                        );
                        if count != 0 {
                            let rest = version.strip_suffix(DIRTY_MARK).unwrap_or(&version);
                            let hash = &rest[fixed..];
                            let room =
                                MAX_VERSION_LEN - fixed - if marked { DIRTY_MARK.len() } else { 0 };
                            assert_eq!(HASH.len().min(room), hash.len(), "{describe}: {version}");
                            assert!(HASH.starts_with(hash), "{describe}: {version}");
                        }
                    }
                }
            }
        }
    }
}
