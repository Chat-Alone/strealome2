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

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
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
        media: media.clone(),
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
    let sse_guard = AbortOnDrop(media.spawn_sse_sync());
    tokio::spawn(async move {
        let _sse_guard = sse_guard;
        axum::serve(listener, app).await.map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};
    use axum::body::{Body, Bytes};
    use axum::extract::State;
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use futures::Stream;
    use tokio::sync::Notify;
    use crate::repository::{Repo, RepoConfig};

    struct SseConnectionGuard {
        connected: Arc<Notify>,
        disconnected: Arc<Notify>,
        sent_initial: bool,
    }

    impl Stream for SseConnectionGuard {
        type Item = Result<Bytes, std::convert::Infallible>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            if !self.sent_initial {
                self.sent_initial = true;
                self.connected.notify_one();
                return Poll::Ready(Some(Ok(Bytes::from_static(b": connected\n\n"))));
            }
            Poll::Pending
        }
    }

    impl Drop for SseConnectionGuard {
        fn drop(&mut self) {
            self.disconnected.notify_one();
        }
    }

    #[tokio::test]
    async fn test_listen_spawns_sse_sync_and_aborts_on_server_shutdown() {
        let connected = Arc::new(Notify::new());
        let disconnected = Arc::new(Notify::new());
        let conn_flag = Arc::new(AtomicBool::new(false));

        let mock_app = Router::new()
            .route(
                "/api/sse/streams",
                get(
                    |State((conn, disc, flag)): State<(
                        Arc<Notify>,
                        Arc<Notify>,
                        Arc<AtomicBool>,
                    )>| async move {
                        flag.store(true, Ordering::SeqCst);
                        let mut headers = HeaderMap::new();
                        headers.insert(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("text/event-stream"),
                        );
                        let stream = SseConnectionGuard {
                            connected: conn,
                            disconnected: disc,
                            sent_initial: false,
                        };
                        (StatusCode::OK, headers, Body::from_stream(stream)).into_response()
                    },
                ),
            )
            .with_state((connected.clone(), disconnected.clone(), conn_flag.clone()));

        let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        let mock_handle = tokio::spawn(async move {
            let _ = axum::serve(mock_listener, mock_app).await;
        });

        let cfg = Arc::new(AppConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            jwt_secret: "listen-test-secret".to_string(),
            jwt_exp_mins: 300,
            jwt_long_exp_days: 7,
            db_path: ":memory:".to_string(),
            liveion_internal_url: format!("http://{mock_addr}"),
            liveion_secret: None,
            public_stun_urls: "stun:stun.cloudflare.com:3478".to_string(),
            room_release_secs: 15,
            max_cover_bytes: 524_288,
            obs_token_exp_hours: 24,
        });
        let repo_cfg = RepoConfig {
            url: Some(":memory:".to_string()),
            username: None,
            password: None,
            database: None,
            schema: Some("strealome".to_string()),
        };
        let repo: Arc<dyn Repository> =
            Arc::new(Repo::open(&repo_cfg).expect("open in-memory sqlite repo"));

        let serve_task = listen(cfg, repo).await;
        tokio::time::timeout(std::time::Duration::from_secs(2), connected.notified())
            .await
            .expect("listen should start SSE sync client");
        assert!(conn_flag.load(Ordering::SeqCst));

        // Abort the server task just like `main.rs` on Ctrl-C and ensure SSE task aborts.
        serve_task.abort();
        let _ = serve_task.await;

        tokio::time::timeout(std::time::Duration::from_secs(2), disconnected.notified())
            .await
            .expect("aborting serve_task should abort SSE sync and drop connection");

        mock_handle.abort();
    }
}
 
