// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Common utility functions.

use serde::de::{DeserializeOwned, Error};
use serde_json::Value;
use std::cmp::Ordering;
use std::env;
use std::ffi::OsStr;

/// Read a boolean from an environment variable. `true` and `1` are true.
///
/// Returns `false` if the variable is not set or has another value.
pub fn bool_from_env<K: AsRef<OsStr>>(key: K) -> bool {
    env::var(key).is_ok_and(|v| v == "true" || v == "1")
}

/// Compare two names: first by the lowercase form of each character, then exactly. Does not
/// allocate.
pub fn cmp_names(a: &str, b: &str) -> Ordering {
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
        .then_with(|| a.cmp(b))
}

/// Deserialize the `msg_data` JSON value of a message into a typed struct.
pub trait DeserializeMsgData: Into<Option<Value>> {
    fn deserialize<T: DeserializeOwned>(self) -> Result<T, serde_json::Error> {
        self.into().map_or_else(
            || Err(serde_json::Error::custom("Missing field: 'msg_data'")),
            T::deserialize,
        )
    }
}

macro_rules! return_fut_ok {
    ($result:expr) => {
        return Box::pin(actix::fut::result(Ok($result)))
    };
}

macro_rules! return_fut_err {
    ($result:expr) => {
        return Box::pin(actix::fut::result(Err($result)))
    };
}

pub(crate) use return_fut_err;
pub(crate) use return_fut_ok;

/// Allocation counts for the `dhat_` tests.
#[cfg(all(test, feature = "dhat-heap"))]
pub mod alloc_count {
    use std::sync::{Mutex, PoisonError};

    /// Runs of the measured code in each test.
    pub const RUNS: u64 = 100;

    /// Only one dhat profiler can run at a time.
    static LOCK: Mutex<()> = Mutex::new(());

    /// Mean allocations of one run, rounded up.
    #[derive(Debug, Clone, Copy)]
    pub struct Allocs {
        pub blocks: u64,
        pub bytes: u64,
    }

    /// Runs `f` once to warm up, then [`RUNS`] times. Returns the result of the last run and the
    /// mean allocations of one measured run. Each run must do the work of one real event: when `f`
    /// changes state that later runs read, change its input in each run. Other threads also count,
    /// so run these tests alone.
    pub fn measure<R>(mut f: impl FnMut() -> R) -> (R, Allocs) {
        let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let _profiler = dhat::Profiler::builder().testing().build();
        let mut result = f();
        let before = dhat::HeapStats::get();
        for _ in 0..RUNS {
            result = f();
        }
        let after = dhat::HeapStats::get();
        let allocs = Allocs {
            blocks: (after.total_blocks - before.total_blocks).div_ceil(RUNS),
            bytes: (after.total_bytes - before.total_bytes).div_ceil(RUNS),
        };
        (result, allocs)
    }
}
