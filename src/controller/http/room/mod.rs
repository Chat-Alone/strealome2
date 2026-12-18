mod cover;
mod create;
mod detail;
mod my;
mod name;
mod obs;
mod response;
mod stream;
mod transfer;
pub mod user;
mod user_list;

use axum::extract::DefaultBodyLimit;
use axum::routing::{get, patch, post, put};
use axum::Router;
use super::{AppState, Jwt, Response};
use response::RoomResp;

pub fn route(path: &str, max_cover_bytes: usize) -> Router<AppState> {
    let inner = Router::new()
        .merge(my::route("/my"))
        .merge(user::route("/user"))
        .merge(create::route("/create"))
        .merge(detail::route("/detail"))
        .merge(transfer::route("/transfer"))
        .route("/{id}/name", put(name::update_room_name))
        .route(
            "/{id}/cover",
            get(cover::get_cover)
                .put(cover::put_cover)
                .delete(cover::delete_cover)
                .layer(DefaultBodyLimit::max(max_cover_bytes.saturating_add(4096))),
        )
        .route("/{id}/obs-credentials", get(obs::get_obs_credentials))
        .route(
            "/{id}/obs-credentials/reset",
            post(obs::reset_obs_credentials),
        )
        .route("/{id}/stream/start", post(stream::start_stream))
        .route(
            "/{id}/stream/{stream_id}/preference",
            patch(stream::update_preference),
        )
        .route("/{id}/stream/stop", post(stream::stop_stream))
        .merge(user_list::route("/user_list"));

    if path == "/" {
        inner
    } else {
        Router::new().nest(path, inner)
    }
}
