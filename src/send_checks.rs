// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Checks in test builds that values which handlers of `ucr-integration` could hold can move
//! between threads. The library needs `Send + Sync + 'static` for handler state. Values that the
//! handlers and the setup flow already hold, and their futures, are checked by the compiler.

use crate::config_store::ConfigStore;
use crate::device::DeviceContext;
use ratv::discovery::Device;
use std::sync::Arc;

const fn handler_state<T: Send + Sync + 'static>() {}

const _: () = {
    handler_state::<Arc<DeviceContext>>();
    handler_state::<ConfigStore>();
    // A found device of a scan.
    handler_state::<Device>();
};
