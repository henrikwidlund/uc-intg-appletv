// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Cover images of the Apple TV devices, served over HTTP on their own port.

mod http;
mod store;

pub use http::serve;
pub use store::ArtworkStore;
