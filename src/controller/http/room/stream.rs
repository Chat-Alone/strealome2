use axum::body::Bytes;
use axum::extract::{Json, Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::service::media::{MediaError, TransportMode, TransportPreference};
use crate::service::room::RoomError;

use super::{AppState, Jwt, Response};

fn default_preference() -> String {
    "auto".to_string()
}

#[derive(Debug, Deserialize)]
pub struct StreamPreferenceReq {
    #[serde(default = "default_preference")]
    pub preference: String,
    #[serde(default)]
    pub p2p_max_viewers: Option<u8>,
}

impl StreamPreferenceReq {
    fn parse_preference(&self) -> Result<TransportPreference, Response> {
        if let Some(max_viewers) = self.p2p_max_viewers {
            if !(1..=6).contains(&max_viewers) {
                return Err(Response::fail(
                    StatusCode::BAD_REQUEST,
                    Some("p2p_max_viewers must be between 1 and 6"),
                ));
            }
        }

        match self.preference.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(TransportPreference::Auto {
                p2p_max_viewers: self.p2p_max_viewers.unwrap_or(3),
            }),
            "sfu" | "force_sfu" => Ok(TransportPreference::ForceSfu),
            "p2p" | "p2p_only" => Ok(TransportPreference::P2pOnly),
            _ => Err(Response::fail(
                StatusCode::BAD_REQUEST,
                Some("Invalid transport preference"),
            )),
        }
    }
}

#[derive(Debug, Deserialize)]
struct StopStreamReq {
    stream_id: Option<String>,
}

#[derive(Serialize)]
struct StartStreamResp {
    stream_id: String,
    transport_mode: TransportMode,
    whip_url: String,
}

#[derive(Serialize)]
struct UpdatePreferenceResp {
    stream_id: String,
    transport_mode: TransportMode,
}

#[derive(Serialize)]
struct StopStreamResp {
    stream_id: String,
}

fn media_error_to_response(err: MediaError) -> Response {
    let status = match &err {
        MediaError::Room(RoomError::RoomNotFound) | MediaError::NotFound(_) => {
            StatusCode::NOT_FOUND
        }
        MediaError::Room(RoomError::UserNotInRoom) | MediaError::Forbidden(_) => {
            StatusCode::FORBIDDEN
        }
        MediaError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
        MediaError::BadRequest(_) | MediaError::Room(_) => StatusCode::BAD_REQUEST,
        MediaError::Upstream(_) | MediaError::UpstreamStatus(_, _) => StatusCode::BAD_GATEWAY,
    };
    Response::fail(status, Some(err.to_string()))
}

pub async fn start_stream(
    jwt: Jwt,
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    Json(req): Json<StreamPreferenceReq>,
) -> Response {
    let preference = match req.parse_preference() {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match state
        .media
        .start_browser_stream(&room_id, jwt.sub, preference)
        .await
    {
        Ok((stream_id, transport_mode)) => Response::success(Some(StartStreamResp {
            stream_id,
            transport_mode,
            whip_url: format!("/rtc/whip/{room_id}"),
        })),
        Err(e) => media_error_to_response(e),
    }
}

pub async fn update_preference(
    jwt: Jwt,
    State(state): State<AppState>,
    Path((room_id, stream_id)): Path<(String, String)>,
    Json(req): Json<StreamPreferenceReq>,
) -> Response {
    let preference = match req.parse_preference() {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    match state
        .media
        .update_preference(&room_id, jwt.sub, &stream_id, preference)
        .await
    {
        Ok(transport_mode) => Response::success(Some(UpdatePreferenceResp {
            stream_id,
            transport_mode,
        })),
        Err(e) => media_error_to_response(e),
    }
}

pub async fn stop_stream(
    jwt: Jwt,
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    body: Bytes,
) -> Response {
    let req = if body.is_empty() {
        StopStreamReq { stream_id: None }
    } else {
        match serde_json::from_slice::<StopStreamReq>(&body) {
            Ok(parsed) => parsed,
            Err(_) => {
                return Response::fail(StatusCode::BAD_REQUEST, Some("Invalid JSON request body"));
            }
        }
    };

    let room = match state.rooms.get_room_by_link(&room_id) {
        Ok(room) => room,
        Err(_) => return Response::fail(StatusCode::NOT_FOUND, Some("Room not found")),
    };

    if room.host_id() != jwt.sub {
        return Response::fail(
            StatusCode::FORBIDDEN,
            Some("Only the host can stop a stream"),
        );
    }

    let target_stream_id = match req.stream_id {
        Some(sid) => sid,
        None => match room.active_stream() {
            Some(session) => session.stream_id,
            None => return Response::fail(StatusCode::NOT_FOUND, Some("No active stream in room")),
        },
    };

    match state
        .media
        .stop_stream(&room_id, &target_stream_id, "host_stopped")
        .await
    {
        Ok(()) => Response::success(Some(StopStreamResp {
            stream_id: target_stream_id,
        })),
        Err(e) => media_error_to_response(e),
    }
}
