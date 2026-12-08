// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! Handle response messages from the Remote.

use crate::controller::{Controller, R2ResponseMsg};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use crate::server::ws::WsConn;
use actix::Addr;
use log::{debug, info, warn};
use std::fmt::{self, Display, Formatter, Write};
use std::str::FromStr;
use std::sync::Arc;
use uc_api::intg::ws::R2Response;
use uc_api::ws::WsMessage;

/// Longest text of the `version` answer in the log, in bytes.
const VERSION_LOG_MAX: usize = 256;

/// Shows at most `max` bytes of the text of a value, cut at a character boundary. A cut text
/// ends with "...". The value stops writing at the cut.
struct Cut<'a, T>(&'a T, usize);

impl<T: Display> Display for Cut<'_, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut out = CutWriter {
            out: f,
            left: self.1,
            cut: false,
        };
        let result = write!(out, "{}", self.0);
        if out.cut { f.write_str("...") } else { result }
    }
}

/// Writes up to `left` bytes to `out`, then fails.
struct CutWriter<'a, 'b> {
    out: &'a mut Formatter<'b>,
    left: usize,
    cut: bool,
}

impl Write for CutWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.cut {
            return Err(fmt::Error);
        }
        if s.len() <= self.left {
            self.left -= s.len();
            return self.out.write_str(s);
        }
        self.cut = true;
        self.out.write_str(&s[..s.floor_char_boundary(self.left)])?;
        Err(fmt::Error)
    }
}

impl WsConn {
    /// Forward a response message to the controller. `version_logged`: the connection has
    /// logged a `version` answer. Only the first one is logged at info: a client can send many.
    pub(crate) fn on_response(
        session_id: &Arc<str>,
        response: WsMessage,
        controller_addr: &Addr<Controller>,
        version_logged: &mut bool,
    ) -> Result<(), ServiceError> {
        let msg = response
            .msg
            .as_deref()
            .ok_or_else(|| ServiceError::BadRequest("Missing property: msg".into()))?;

        debug!("[{session_id}] Got response: {}", RemoteText(msg));

        if let Ok(resp_msg) = R2Response::from_str(msg) {
            // The answer to the `get_version` request that the driver sends at each connect.
            if resp_msg == R2Response::Version
                && !*version_logged
                && let Some(data) = &response.msg_data
            {
                *version_logged = true;
                info!(
                    "[{session_id}] Remote version: {}",
                    Cut(data, VERSION_LOG_MAX)
                );
            }
            controller_addr.do_send(R2ResponseMsg {
                ws_id: session_id.clone(),
                msg: resp_msg,
            });
        } else {
            warn!("[{session_id}] Unknown response: {}", RemoteText(msg));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Cut;
    use serde_json::json;

    #[test]
    fn cut_limits_the_text() {
        // A short text is not changed.
        assert_eq!("abc", Cut(&"abc", 3).to_string());
        assert_eq!("", Cut(&"", 0).to_string());
        assert_eq!("ab...", Cut(&"abc", 2).to_string());
        // The cut is at a character boundary.
        assert_eq!("a...", Cut(&"a\u{e9}b", 2).to_string());
        assert_eq!("a\u{e9}...", Cut(&"a\u{e9}b", 3).to_string());
        // A value that writes in parts.
        let data = json!({ "os": "2.12.0", "api": "0.14.0" });
        let full = data.to_string();
        assert_eq!(full, Cut(&data, full.len()).to_string());
        assert_eq!(format!("{}...", &full[..9]), Cut(&data, 9).to_string());
        let long = json!({ "os": "x".repeat(1000) });
        assert_eq!(10 + 3, Cut(&long, 10).to_string().len());
    }
}
