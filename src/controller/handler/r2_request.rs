// Copyright (c) 2023 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Handler for [`R2RequestMsg`].

use crate::controller::devices::Trigger;
use crate::controller::handler::setup::{SetDriverUserDataMsg, SetupDriverMsg};
use crate::controller::{
    Controller, R2RequestMsg, SendWsMessage, device_state_event, response_text,
};
use crate::errors::ServiceError;
use crate::util::{DeserializeMsgData, return_fut_err, return_fut_ok};
use crate::{APP_VERSION, built_info};
use actix::{Handler, ResponseFuture};
use log::{debug, warn};
use serde::Deserialize;
use serde_json::Value;
use strum::EnumMessage;
use uc_api::intg::ws::{
    AvailableEntitiesFilter, AvailableEntitiesMsgData, DriverVersionMsgData, R2Request,
};
use uc_api::intg::{IntegrationDriverUpdate, IntegrationVersion};
use uc_api::ws::WsMessage;

/// Integration-API version from the `uc_api` dependency.
fn api_version() -> &'static str {
    built_info::DEPENDENCIES
        .iter()
        .find(|p| p.0 == "uc_api")
        .map_or("?", |v| v.1)
}

/// `msg_data` of `get_available_entities`.
#[derive(Deserialize)]
struct AvailableEntitiesRequest {
    filter: Option<AvailableEntitiesFilter>,
}

/// Driver name and versions, for `get_driver_version` and the `authentication` message.
pub(crate) fn driver_version(metadata: &IntegrationDriverUpdate) -> DriverVersionMsgData {
    DriverVersionMsgData {
        name: metadata.name.as_ref().and_then(|n| n.get("en").cloned()),
        version: Some(IntegrationVersion {
            api: Some(api_version().into()),
            driver: Some(APP_VERSION.into()),
        }),
    }
}

impl Handler<R2RequestMsg> for Controller {
    type Result = ResponseFuture<Result<Option<SendWsMessage>, ServiceError>>;

    #[allow(clippy::too_many_lines)]
    fn handle(&mut self, msg: R2RequestMsg, ctx: &mut Self::Context) -> Self::Result {
        debug!("R2RequestMsg: {:?}", msg.request);
        // A Remote that sends a request is awake: not in standby and not after `disconnect`.
        let Some(woke) = self.wake(&msg.ws_id) else {
            // The connection adds its session before it reads, so this is a driver fault, or a
            // request that waited for a full controller mailbox while the connection closed.
            warn!("[{}] Request without a session", msg.ws_id);
            return_fut_err!(ServiceError::NotFound("No session found".into()));
        };
        if woke {
            self.update_connections(Trigger::Wake);
        }

        let req_id = msg.req_id;
        // Answered with an event, so it has no response message. Sent from here, so that a later
        // `device_state` event cannot be sent first. Missed states come after it, as at
        // `exit_standby`.
        if msg.request == R2Request::GetDeviceState {
            self.send_r2_response(&msg.ws_id, device_state_event(self.device_state));
            if woke {
                self.send_missed_states(&msg.ws_id);
            }
            return_fut_ok!(None);
        }
        // The answer of `get_entity_states` holds the missed states.
        if woke && msg.request != R2Request::GetEntityStates {
            self.send_missed_states(&msg.ws_id);
        }
        let Some(resp_msg) = msg.request.get_message() else {
            return_fut_err!(ServiceError::InternalServerError(format!(
                "No response message for {}",
                msg.request
            )));
        };

        // Driver and setup requests.
        match msg.request {
            R2Request::GetDriverVersion => {
                return_fut_ok!(Some(
                    WsMessage::response(req_id, resp_msg, driver_version(&self.drv_metadata))
                        .into()
                ));
            }
            R2Request::GetDriverMetadata => {
                return_fut_ok!(Some(
                    WsMessage::response(req_id, resp_msg, &self.drv_metadata).into()
                ));
            }
            // The setup messages are handled here and not sent to the mailbox again, so a later
            // event (for example abort_driver_setup) cannot be handled first.
            R2Request::SetupDriver => {
                let ws_id = msg.ws_id.to_string();
                let result = msg
                    .deserialize()
                    .map_err(invalid_setup_data)
                    .and_then(|data| {
                        let ack = Some((req_id, resp_msg));
                        self.handle(SetupDriverMsg { ws_id, data, ack }, ctx)
                    });
                // The handler has sent the acknowledgment.
                return Box::pin(async move { result.map(|()| None) });
            }
            R2Request::SetDriverUserData => {
                let ws_id = msg.ws_id.to_string();
                let result = msg
                    .deserialize()
                    .map_err(invalid_setup_data)
                    .and_then(|data| {
                        let ack = Some((req_id, resp_msg));
                        self.handle(SetDriverUserDataMsg { ws_id, data, ack }, ctx)
                    });
                // The handler has sent the acknowledgment.
                return Box::pin(async move { result.map(|()| None) });
            }
            _ => {}
        }

        // Entity requests work in every state, also during a setup flow: the configured devices
        // keep running. Without devices the lists are empty and commands get 404.
        match msg.request {
            R2Request::GetAvailableEntities => {
                let filter = match msg.msg_data.filter(|v| !v.is_null()) {
                    Some(data) => match serde_json::from_value::<AvailableEntitiesRequest>(data) {
                        Ok(request) => request.filter,
                        Err(e) => return_fut_err!(e.into()),
                    },
                    None => None,
                };
                let entity_type = filter.as_ref().and_then(|f| f.entity_type);
                let msg_data = AvailableEntitiesMsgData {
                    available_entities: self.available_entities(entity_type),
                    filter,
                };
                return_fut_ok!(Some(WsMessage::response(req_id, resp_msg, msg_data).into()));
            }
            R2Request::GetEntityStates => {
                // The controller sends the answer itself, at once or later.
                if let Err(e) = self.answer_states(msg.ws_id, req_id, resp_msg, ctx) {
                    return_fut_err!(e);
                }
                return_fut_ok!(None);
            }
            R2Request::SubscribeEvents => {
                let ws_id = msg.ws_id.clone();
                let ids = match entity_ids(msg.msg_data) {
                    Ok(ids) => ids,
                    Err(e) => return_fut_err!(e.into()),
                };
                // Sent from here, so that the answer comes before the states that the
                // subscription sends.
                match response_text(req_id, resp_msg, Value::Null) {
                    Ok(text) => self.send_r2_response(&ws_id, SendWsMessage::Text(text)),
                    Err(e) => return_fut_err!(e),
                }
                self.subscribe(&ws_id, ids);
                return_fut_ok!(None);
            }
            R2Request::UnsubscribeEvents => {
                let ws_id = msg.ws_id.clone();
                match entity_ids(msg.msg_data) {
                    Ok(ids) => self.unsubscribe(&ws_id, ids.as_deref()),
                    Err(e) => return_fut_err!(e.into()),
                }
                return_fut_ok!(Some(
                    WsMessage::response(req_id, resp_msg, Value::Null).into()
                ));
            }
            R2Request::EntityCommand => self.entity_command(msg, ctx),
            R2Request::BrowseMedia => self.browse_media(msg, resp_msg),
            R2Request::SearchMedia => {
                return_fut_err!(ServiceError::NotSupported("search_media".into()))
            }
            // Handled above. Listed so that the compiler reports new variants.
            R2Request::GetDriverVersion
            | R2Request::GetDriverMetadata
            | R2Request::GetDeviceState
            | R2Request::SetupDriver
            | R2Request::SetDriverUserData => {
                return_fut_err!(ServiceError::InternalServerError(format!(
                    "Request {} not handled",
                    msg.request
                )))
            }
        }
    }
}

/// Error for setup data that cannot be read. The text of the parse error can hold a value of the
/// data, for example a PIN that is a number, so it is not used.
fn invalid_setup_data(_: serde_json::Error) -> ServiceError {
    ServiceError::BadRequest("Invalid setup data".into())
}

/// `msg_data` of `subscribe_events` and `unsubscribe_events`.
#[derive(serde::Deserialize)]
struct EntityIds {
    entity_ids: Option<Vec<String>>,
}

/// Entity ids of a (un)subscribe request. `None` (no `msg_data`, no ids or `null` ids) means all
/// entities.
fn entity_ids(msg_data: Option<Value>) -> Result<Option<Vec<String>>, serde_json::Error> {
    Ok(msg_data
        .filter(|v| !v.is_null())
        .map(serde_json::from_value::<EntityIds>)
        .transpose()?
        .and_then(|ids| ids.entity_ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn entity_ids_missing_means_all() {
        assert_eq!(None, entity_ids(None).expect("ok"));
        assert_eq!(None, entity_ids(Some(Value::Null)).expect("ok"));
        assert_eq!(None, entity_ids(Some(json!({}))).expect("ok"));
        assert_eq!(
            None,
            entity_ids(Some(json!({ "entity_ids": null }))).expect("ok")
        );
        assert_eq!(
            Some(Vec::new()),
            entity_ids(Some(json!({ "entity_ids": [] }))).expect("ok")
        );
        assert_eq!(
            Some(vec!["a".to_string()]),
            entity_ids(Some(json!({ "entity_ids": ["a"] }))).expect("ok")
        );
        assert!(entity_ids(Some(json!({ "entity_ids": "a" }))).is_err());
    }

    /// Setup data with a key that a newer Remote can add is read. With both answer keys,
    /// `input_values` is used.
    #[test]
    fn setup_data_with_more_keys_is_read() {
        use uc_api::intg::IntegrationSetup;

        let read = |data: Value| {
            R2RequestMsg {
                ws_id: "a".into(),
                req_id: 1,
                request: R2Request::SetDriverUserData,
                msg_data: Some(data),
            }
            .deserialize::<IntegrationSetup>()
        };
        for data in [
            json!({ "input_values": { "pin": "1234" }, "new": 1 }),
            json!({ "input_values": { "pin": "1234" }, "confirm": true }),
        ] {
            let read = read(data.clone());
            assert!(
                matches!(read, Ok(IntegrationSetup::InputValues(_))),
                "{data}"
            );
        }
        let data = json!({ "confirm": true, "new": 1 });
        assert!(
            matches!(read(data.clone()), Ok(IntegrationSetup::Confirm(true))),
            "{data}"
        );
    }

    /// The error for bad setup data has no value of the data.
    #[actix::test]
    async fn bad_setup_data_error_has_no_value() {
        use crate::controller::test_util::{connect, controller};

        let controller = controller("setup-data-error");
        let _remote = connect(&controller, "a").await;
        let requests = [
            (
                R2Request::SetDriverUserData,
                Some(json!({ "input_values": { "pin": 1234 } })),
            ),
            (
                R2Request::SetupDriver,
                Some(json!({ "setup_data": { "pin": 1234 } })),
            ),
            (R2Request::SetupDriver, None),
        ];
        for (request, msg_data) in requests {
            let result = controller
                .send(R2RequestMsg {
                    ws_id: "a".into(),
                    req_id: 1,
                    request,
                    msg_data,
                })
                .await
                .expect("send");
            assert_eq!(
                Err(ServiceError::BadRequest("Invalid setup data".into())),
                result.map(|_| ()),
                "{request}"
            );
        }
    }
}
