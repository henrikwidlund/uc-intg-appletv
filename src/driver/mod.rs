// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The parts of the driver that connect the device actors to `ucr-integration`: the device list,
//! the link of each device, the command handlers, and the voice handler.

pub mod handlers;
pub mod host;
pub mod link;
pub mod lost_pairing;
pub mod manager;
pub mod position;
pub mod voice;
