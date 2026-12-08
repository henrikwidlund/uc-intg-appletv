// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! Handle response messages from the Remote.

use crate::controller::{Controller, R2ResponseMsg};
use crate::errors::ServiceError;
use crate::logging::{RemoteError, RemoteText};
use crate::server::ws::WsConn;
use actix::Addr;
use log::{debug, info, warn};
use std::str::FromStr;
use std::sync::Arc;
use uc_api::intg::ws::R2Response;
use uc_api::ws::WsMessage;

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
                info!("[{session_id}] Remote version: {}", RemoteError(data));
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
