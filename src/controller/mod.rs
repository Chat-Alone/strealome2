mod error;
mod response;
mod jwt;
mod http;
mod ws;

use std::sync::Arc;
use axum::Router;
use chrono::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use error::Error;
pub use jwt::{Jwt, JwtAuthMethod, JwtDomain, ObsPublishClaims};
pub use response::Response;
use crate::config::AppConfig;
use crate::repository::Repository;
use crate::service::media::MediaService;
use crate::service::room::Rooms;

#[macro_export]
macro_rules! unwrap {
    ($result:expr) => {
        match $result {
            Ok(v) => v,
            Err(e) => return Error::from(e).into_response(),
        }
    };
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub repository: Arc<dyn Repository>,
    pub rooms: Rooms,
    pub media: MediaService,
    pub jwt_auth_method: JwtAuthMethod,
    pub jwt_secret: String,
    pub jwt_exp_duration: Duration,
    pub jwt_exp_dur_long: Duration,
    pub jwt_domain: JwtDomain,
}

/// Build the combined HTTP and WebSocket Axum router.
pub fn build_router(http_state: AppState, ws_state: AppState) -> Router {
    Router::new()
        .merge(http::route("/", http_state))
        .merge(ws::route("/ws", ws_state))
}

pub async fn listen(
    config: Arc<AppConfig>,
    repo: Arc<dyn Repository>,
) -> JoinHandle<Result<(), String>> {
    let rooms = Rooms::with_release_duration(config.room_release_duration());
    let media = MediaService::new(config.clone(), rooms.clone());
    let jwt_exp_duration = config.jwt_exp_duration();
    let jwt_exp_dur_long = config.jwt_long_exp_duration();

    let http_state = AppState {
        config: config.clone(),
        rooms: rooms.clone(),
        media: media.clone(),
        repository: repo.clone(),
        jwt_auth_method: JwtAuthMethod::Cookie,
        jwt_secret: config.jwt_secret.clone(),
        jwt_exp_duration,
        jwt_exp_dur_long,
        jwt_domain: JwtDomain::Http,
    };

    let chat_ws_state = AppState {
        config: config.clone(),
        rooms,
        media,
        repository: repo,
        jwt_auth_method: JwtAuthMethod::Query,
        jwt_secret: config.jwt_secret.clone(),
        jwt_exp_duration,
        jwt_exp_dur_long,
        jwt_domain: JwtDomain::WebSocketChat,
    };

    let app = build_router(http_state, chat_ws_state);

    let listener = TcpListener::bind(config.bind_addr.as_str()).await.unwrap();
    println!("Listening on http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.map_err(|e| e.to_string())
    })
}
 
