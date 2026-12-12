// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Checks in test builds that the values and futures which the handlers of `ucr-integration` hold
//! can move between threads. The library needs `Send + Sync + 'static` for handler state and
//! `Send` for the futures of handlers and setup flows.

use crate::config_store::{ConfigStore, DeviceConfig};
use crate::device::discovery;
use crate::device::{DeviceAddr, DeviceContext};
use ratv::discovery::Device;
use ratv::{Credentials, Endpoints, PairOptions, PinPrompt};
use std::sync::Arc;

const fn handler_state<T: Send + Sync + 'static>() {}

fn future<F: Future + Send>(_: &F) {}

const _: () = {
    handler_state::<DeviceAddr>();
    handler_state::<Arc<DeviceContext>>();
    handler_state::<ConfigStore>();
    // What a setup flow holds over an await: found devices, a pairing result, a configuration.
    handler_state::<Device>();
    handler_state::<Credentials>();
    handler_state::<DeviceConfig>();
};

/// The futures of discovery and pairing are `Send`. The closures are only type checked, never
/// called.
#[test]
fn setup_futures_are_send() {
    future(&discovery::scan_apple_tvs(None));
    let _ = |cfg: &DeviceConfig| future(&discovery::find(cfg));
    let _ = |endpoints: &Endpoints, options: &PairOptions| future(&ratv::pair(endpoints, options));
    let _ = |prompt: PinPrompt| future(&prompt.finish("1234"));
}
