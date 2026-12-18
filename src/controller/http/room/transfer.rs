use axum::extract::{Json, State};
use axum::http::StatusCode;
use axum::{routing, Router};
use super::{AppState, Jwt, Response};

#[derive(serde::Deserialize)]
struct PostRequest {
    room: String,
    target_id: i32,
}

async fn post(jwt: Jwt, State(s): State<AppState>, Json(req): Json<PostRequest>) -> Response {
    let PostRequest {
        room: target_room,
        target_id: new_host_id,
    } = req;

    let room = match s.rooms.get_room_by_link(&target_room) {
        Ok(room) => room,
        Err(e) => return e.into(),
    };

    if room.host_id() != jwt.sub {
        return Response::fail(
            StatusCode::FORBIDDEN,
            Some("Only the host can transfer ownership"),
        );
    }

    let removed_stream = match s.rooms.change_host(&target_room, new_host_id).await {
        Ok(stream) => stream,
        Err(e) => return e.into(),
    };

    if let Some(old_stream) = removed_stream {
        s.media
            .teardown_session(&target_room, old_stream, "host_transferred")
            .await;
    }

    Response::success::<()>(None)
}

pub fn route(path: &str) -> Router<AppState> {
    Router::new().route(path, routing::post(post))
}
