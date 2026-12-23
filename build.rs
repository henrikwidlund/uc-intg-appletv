// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

// Build scripts fail on errors.
#![allow(clippy::unwrap_used)]

use std::env;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::Command;

#[path = "build_version.rs"]
mod build_version;

/// The files and folders that go into the build. A change in one of them runs this script again
/// and sets the dirty flag.
const BUILD_INPUTS: [&str; 9] = [
    "build.rs",
    "build_version.rs",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo",
    "src",
    "resources",
    "locales",
];

fn main() {
    rerun_if_git_changed();

    let version = version();
    build_version::check_length(&version).unwrap_or_else(|e| panic!("{e}"));
    let release_date = env::var("UC_RELEASE_DATE")
        .ok()
        .filter(|d| !d.trim().is_empty());

    // Write the version and the release date to `git_built.rs`.
    write_git_info(&version, release_date.as_deref().map(str::trim));
}

/// The version of the driver: `UC_VERSION` without a leading `v`, else the version from git, else
/// the package version with `-non-git`. A build without git, for example in Docker, gets the
/// version from `UC_VERSION`.
fn version() -> String {
    match env::var("UC_VERSION") {
        Ok(v) if !v.trim().is_empty() => v.trim().trim_start_matches('v').to_owned(),
        _ => get_git_version().map_or_else(
            || format!("{}-non-git", env::var("CARGO_PKG_VERSION").unwrap()),
            |v| build_version::fit_version(&v, is_git_dirty()).unwrap_or_else(|e| panic!("{e}")),
        ),
    }
}

/// The output of `git describe` without the leading `v`, or the commit hash when there is no
/// version tag.
fn get_git_version() -> Option<String> {
    let output = Command::new("git")
        .args([
            "describe", "--match", "v[0-9]*", "--tags", "--long", "--always", "HEAD",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8(output.stdout).ok()?;
    Some(version.trim().trim_start_matches('v').to_owned())
}

/// Run the build script again when the commit or tags change.
///
/// Any `rerun-if-changed` turns off the default check of all package files, so the files used by
/// this script are listed too.
fn rerun_if_git_changed() {
    // Changed files, for the dirty flag. Cargo checks all files in a folder.
    for path in BUILD_INPUTS {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-env-changed=UC_VERSION");
    println!("cargo:rerun-if-env-changed=UC_RELEASE_DATE");

    let Ok(output) = Command::new("git")
        .args(["rev-parse", "--git-dir", "--git-common-dir"])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let Ok(text) = String::from_utf8(output.stdout) else {
        return;
    };
    let mut lines = text.lines();
    let (Some(git_dir), Some(common_dir)) = (lines.next(), lines.next()) else {
        return;
    };
    let git_dir = Path::new(git_dir);
    let common_dir = Path::new(common_dir);

    let head = git_dir.join("HEAD");
    rerun_if_exists(&head);
    // The file of the current branch, for example `refs/heads/main`.
    if let Ok(head) = std::fs::read_to_string(&head)
        && let Some(reference) = head.strip_prefix("ref: ")
    {
        rerun_if_exists(&common_dir.join(reference.trim()));
    }
    rerun_if_exists(&common_dir.join("refs/tags"));
    rerun_if_exists(&common_dir.join("packed-refs"));
    // Changes to tracked files, for the dirty flag.
    rerun_if_exists(&git_dir.join("index"));
    // The ignore rules decide which files that git does not track count for the dirty flag.
    rerun_if_exists(Path::new(".gitignore"));
    rerun_if_exists(&common_dir.join("info/exclude"));
}

fn rerun_if_exists(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn is_git_dirty() -> bool {
    // Check if the build inputs have changes that are not committed, or files that git does not
    // track. `git status` prints one line for each of them, and none for ignored files. It
    // compares the content, so files that were touched but not changed are not dirty. With
    // `--no-optional-locks` it does not write the index. `--untracked-files=normal` lists files
    // that git does not track also when the git configuration turns that off.
    Command::new("git")
        .args([
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=normal",
            "--",
        ])
        .args(BUILD_INPUTS)
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.is_empty())
}

fn write_git_info(version: &str, release_date: Option<&str>) {
    let out_dir = env::var("OUT_DIR").unwrap();
    let dest_path = Path::new(&out_dir).join("git_built.rs");
    let mut f = File::create(&dest_path).unwrap();

    writeln!(f, "// Version information generated at build time").unwrap();
    writeln!(f, "pub const VERSION: &str = {version:?};").unwrap();
    writeln!(
        f,
        "pub const RELEASE_DATE: Option<&'static str> = {release_date:?};"
    )
    .unwrap();
}
