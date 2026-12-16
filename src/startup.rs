// Copyright (c) 2024 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

/// Build information: the version and the release date.
pub mod built_info {
    include!(concat!(env!("OUT_DIR"), "/git_built.rs"));
}

/// Version of the driver, from `build.rs`.
pub const APP_VERSION: &str = built_info::VERSION;

/// Tests of the version rule of `build.rs`.
#[cfg(test)]
#[path = "../build_version.rs"]
mod build_version;
