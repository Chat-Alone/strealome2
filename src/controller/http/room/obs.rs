use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::controller::ObsPublishClaims;
use crate::service::media::{MediaError, StreamSource};
use crate::service::room::Room;

use super::{AppState, Jwt, Response};

#[derive(Serialize)]
struct ObsCredentialsResp {
    whip_url: String,
    bearer_token: String,
    expires_at: DateTime<Utc>,
}

fn require_host_room(state: &AppState, room_id: &str, user_id: i32, action: &str) -> Result<Room, Response> {
    let room = state
        .rooms
        .get_room_by_link(room_id)
        .map_err(|_| Response::fail(StatusCode::NOT_FOUND, Some("Room not found")))?;

    if room.host_id() != user_id {
        return Err(Response::fail(
            StatusCode::FORBIDDEN,
            Some(format!("Only the host can {action}")),
        ));
    }
    Ok(room)
}

fn build_obs_credentials(
    room_id: &str,
    host_id: i32,
    token_version: u64,
    state: &AppState,
) -> Result<ObsCredentialsResp, Response> {
    let claims = ObsPublishClaims::new(
        host_id,
        room_id,
        token_version,
        state.config.obs_token_exp_duration(),
    );
    let bearer_token = claims.encode(&state.jwt_secret).map_err(|e| {
        Response::fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(format!("Failed to sign OBS credentials: {e}")),
        )
    })?;
    let expires_at = DateTime::<Utc>::from_timestamp(claims.exp, 0).unwrap_or_else(Utc::now);
    Ok(ObsCredentialsResp {
        whip_url: format!("/rtc/whip/{room_id}"),
        bearer_token,
        expires_at,
    })
}

pub async fn get_obs_credentials(
    jwt: Jwt,
    State(state): State<AppState>,
    Path(room_id): Path<String>,
) -> Response {
    let room = match require_host_room(&state, &room_id, jwt.sub, "access OBS credentials") {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    match build_obs_credentials(&room_id, jwt.sub, room.obs_token_version(), &state) {
        Ok(creds) => Response::success(Some(creds)),
        Err(resp) => resp,
    }
}

pub async fn reset_obs_credentials(
    jwt: Jwt,
    State(state): State<AppState>,
    Path(room_id): Path<String>,
) -> Response {
    let room = match require_host_room(&state, &room_id, jwt.sub, "reset OBS credentials") {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let new_ver = room.bump_obs_token_version();

    // Collect OBS stream IDs before calling stop_stream so no DashMap guard crosses `.await`.
    let obs_stream_ids: Vec<String> = room
        .streams()
        .iter()
        .filter(|entry| entry.value().source == StreamSource::Obs)
        .map(|entry| entry.key().clone())
        .collect();

    for sid in obs_stream_ids {
        if let Err(e) = state.media.stop_stream(&room_id, &sid, "token_reset").await {
            if !matches!(e, MediaError::NotFound(_)) {
                eprintln!("Failed to stop OBS stream {sid} during token reset: {e}");
            }
        }
    }

    match build_obs_credentials(&room_id, jwt.sub, new_ver, &state) {
        Ok(creds) => Response::success(Some(creds)),
        Err(resp) => resp,
    }
}
