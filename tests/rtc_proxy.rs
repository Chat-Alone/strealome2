use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{patch, post};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use strealome::config::AppConfig;
use strealome::controller::{AppState, Jwt, JwtAuthMethod, JwtDomain, build_router};
use strealome::model::chat::{Event as ChatEvent, Payload as ChatPayload, Signal as ChatSignal};
use strealome::model::user::UserModel;
use strealome::repository::{Repo, RepoConfig};
use strealome::service::media::{MediaService, StreamSession, StreamSource};
use strealome::service::room::Rooms;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TEST_JWT_SECRET: &str = "rtc-proxy-test-jwt-secret";
const TEST_LIVEION_SECRET: &str = "liveion-test-secret";

#[derive(Clone)]
struct MockLiveion {
    expected_secret: String,
    seq: Arc<AtomicUsize>,
    whip_calls: Arc<Mutex<Vec<(String, Option<String>, Option<String>, String)>>>,
    whep_calls: Arc<Mutex<Vec<(String, Option<String>, Option<String>, String)>>>,
    patch_calls: Arc<Mutex<Vec<(String, Option<String>, Option<String>, Option<String>, String)>>>,
    delete_calls: Arc<Mutex<Vec<(String, Option<String>)>>>,
}

impl MockLiveion {
    fn new(expected_secret: &str) -> Self {
        Self {
            expected_secret: expected_secret.to_string(),
            seq: Arc::new(AtomicUsize::new(0)),
            whip_calls: Arc::new(Mutex::new(Vec::new())),
            whep_calls: Arc::new(Mutex::new(Vec::new())),
            patch_calls: Arc::new(Mutex::new(Vec::new())),
            delete_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn check_auth(&self, headers: &HeaderMap) -> bool {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        auth == Some(&format!("Bearer {}", self.expected_secret))
    }
}

async fn mock_whip(
    State(mock): State<MockLiveion>,
    Path(stream): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    if !mock.check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Bytes::new()).into_response();
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    mock.whip_calls.lock().unwrap().push((
        stream,
        auth,
        content_type,
        String::from_utf8_lossy(&body).into_owned(),
    ));

    let id = mock.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::LOCATION,
        HeaderValue::from_str(&format!("/session/whip-{id}")).unwrap(),
    );
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/sdp"),
    );
    resp_headers.insert(header::ETAG, HeaderValue::from_static("\"e1\""));
    resp_headers.append(
        header::LINK,
        HeaderValue::from_static("<stun:test:3478>; rel=\"ice-server\""),
    );
    resp_headers.append(
        header::LINK,
        HeaderValue::from_static("<turn:turn.test:3478>; rel=\"ice-server\""),
    );
    (
        StatusCode::CREATED,
        resp_headers,
        Bytes::from_static(b"v=0\r\ns=mock-whip-answer\r\n"),
    )
        .into_response()
}

async fn mock_whep(
    State(mock): State<MockLiveion>,
    Path(stream): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    if !mock.check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Bytes::new()).into_response();
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    mock.whep_calls.lock().unwrap().push((
        stream,
        auth,
        content_type,
        String::from_utf8_lossy(&body).into_owned(),
    ));

    let id = mock.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::LOCATION,
        HeaderValue::from_str(&format!("/session/whep-{id}")).unwrap(),
    );
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/sdp"),
    );
    resp_headers.insert(header::ETAG, HeaderValue::from_static("\"e1\""));
    resp_headers.append(
        header::LINK,
        HeaderValue::from_static("<stun:test:3478>; rel=\"ice-server\""),
    );
    resp_headers.append(
        header::LINK,
        HeaderValue::from_static("<turn:turn.test:3478>; rel=\"ice-server\""),
    );
    (
        StatusCode::CREATED,
        resp_headers,
        Bytes::from_static(b"v=0\r\ns=mock-whep-answer\r\n"),
    )
        .into_response()
}

async fn mock_patch_session(
    State(mock): State<MockLiveion>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    if !mock.check_auth(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let if_match = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    mock.patch_calls.lock().unwrap().push((
        id,
        auth,
        content_type,
        if_match,
        String::from_utf8_lossy(&body).into_owned(),
    ));

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::ETAG, HeaderValue::from_static("\"e2\""));
    (StatusCode::NO_CONTENT, resp_headers).into_response()
}

async fn mock_delete_session(
    State(mock): State<MockLiveion>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !mock.check_auth(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    mock.delete_calls.lock().unwrap().push((id, auth));
    StatusCode::OK.into_response()
}

async fn spawn_mock_liveion(mock: MockLiveion) -> (String, JoinHandle<()>) {
    let app = Router::new()
        .route("/whip/{stream}", post(mock_whip))
        .route("/whep/{stream}", post(mock_whep))
        .route(
            "/session/{id}",
            patch(mock_patch_session).delete(mock_delete_session),
        )
        .with_state(mock);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

struct TestApp {
    router: Router,
    rooms: Rooms,
    media: MediaService,
    config: Arc<AppConfig>,
    host_id: i32,
    member_id: i32,
    outsider_id: i32,
    mock: MockLiveion,
    mock_handle: JoinHandle<()>,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        self.mock_handle.abort();
    }
}

async fn setup_test_app() -> TestApp {
    let mock = MockLiveion::new(TEST_LIVEION_SECRET);
    let (liveion_url, mock_handle) = spawn_mock_liveion(mock.clone()).await;

    let config = Arc::new(AppConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        jwt_secret: TEST_JWT_SECRET.to_string(),
        jwt_exp_mins: 300,
        jwt_long_exp_days: 7,
        db_path: ":memory:".to_string(),
        liveion_internal_url: liveion_url,
        liveion_secret: Some(TEST_LIVEION_SECRET.to_string()),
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
    let repo: Arc<dyn strealome::repository::Repository> =
        Arc::new(Repo::open(&repo_cfg).expect("open in-memory sqlite repo"));

    repo.create(UserModel::new_user("host_user".to_string(), "pass1234".to_string()))
        .await;
    repo.create(UserModel::new_user("member_user".to_string(), "pass1234".to_string()))
        .await;
    repo.create(UserModel::new_user("outsider_user".to_string(), "pass1234".to_string()))
        .await;

    let host_id = repo.find_by_name("host_user").await.unwrap().unwrap().id;
    let member_id = repo.find_by_name("member_user").await.unwrap().unwrap().id;
    let outsider_id = repo
        .find_by_name("outsider_user")
        .await
        .unwrap()
        .unwrap()
        .id;

    let rooms = Rooms::with_release_duration(config.room_release_duration());
    let media = MediaService::new(config.clone(), rooms.clone());

    let http_state = AppState {
        config: config.clone(),
        repository: repo.clone(),
        rooms: rooms.clone(),
        media: media.clone(),
        jwt_auth_method: JwtAuthMethod::Cookie,
        jwt_secret: TEST_JWT_SECRET.to_string(),
        jwt_exp_duration: config.jwt_exp_duration(),
        jwt_exp_dur_long: config.jwt_long_exp_duration(),
        jwt_domain: JwtDomain::Http,
    };

    let ws_state = AppState {
        config: config.clone(),
        repository: repo,
        rooms: rooms.clone(),
        media: media.clone(),
        jwt_auth_method: JwtAuthMethod::Query,
        jwt_secret: TEST_JWT_SECRET.to_string(),
        jwt_exp_duration: config.jwt_exp_duration(),
        jwt_exp_dur_long: config.jwt_long_exp_duration(),
        jwt_domain: JwtDomain::WebSocketChat,
    };

    let router = build_router(http_state, ws_state);

    TestApp {
        router,
        rooms,
        media,
        config,
        host_id,
        member_id,
        outsider_id,
        mock,
        mock_handle,
    }
}

fn cookie_for(user_id: i32, config: &AppConfig) -> String {
    let token = Jwt::http(user_id, config.jwt_exp_duration())
        .encode(&config.jwt_secret)
        .expect("encode jwt");
    format!("token={token}")
}

async fn send_json(
    router: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let req_body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let req = builder.body(req_body).unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json_val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json_val)
}

async fn send_rtc(
    router: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    bearer: Option<&str>,
    content_type: Option<&str>,
    if_match: Option<&str>,
    body: &[u8],
) -> (StatusCode, HeaderMap, Bytes) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    if let Some(im) = if_match {
        builder = builder.header(header::IF_MATCH, im);
    }
    let req = builder.body(Body::from(body.to_vec())).unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let resp_body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, resp_body)
}

fn drain_events(rx: &mut mpsc::Receiver<Arc<ChatSignal>>) -> Vec<ChatEvent> {
    let mut events = Vec::new();
    while let Ok(sig) = rx.try_recv() {
        if let ChatPayload::Event(ev) = sig.payload() {
            events.push(ev.clone());
        }
    }
    events
}

#[tokio::test]
async fn test_browser_host_whip_and_member_whep_rewrite_location_and_forward_headers() {
    let app = setup_test_app().await;
    let room = app.rooms.create_host_by(app.host_id, "RtcRoom".into()).await;
    let link = room.share_link();

    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, mut rx2) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    app.rooms.join_room(&link, app.member_id, tx2).await.unwrap();
    let _ = drain_events(&mut rx2);

    let host_cookie = cookie_for(app.host_id, &app.config);
    let member_cookie = cookie_for(app.member_id, &app.config);

    // Host starts SFU browser stream and publishes WHIP offer
    let (start_status, start_body) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/start"),
        Some(&host_cookie),
        Some(json!({ "preference": "sfu" })),
    )
    .await;
    assert_eq!(start_status, StatusCode::OK);
    let stream_id = start_body["payload"]["stream_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (whip_status, whip_headers, whip_body) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link}"),
        Some(&host_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n",
    )
    .await;

    assert_eq!(whip_status, StatusCode::CREATED);
    let whip_loc = whip_headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(whip_loc.starts_with("/rtc/session/"));
    let whip_proxy_id = whip_loc.trim_start_matches("/rtc/session/");
    assert!(app.media.lookup_proxy_session(whip_proxy_id).is_some());
    assert_eq!(
        whip_headers.get(header::CONTENT_TYPE).unwrap(),
        "application/sdp"
    );
    assert_eq!(whip_headers.get(header::ETAG).unwrap(), "\"e1\"");
    let whip_links: Vec<&str> = whip_headers
        .get_all(header::LINK)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert_eq!(
        whip_links,
        vec![
            "<stun:test:3478>; rel=\"ice-server\"",
            "<turn:turn.test:3478>; rel=\"ice-server\"",
        ]
    );
    assert_eq!(whip_body.as_ref(), b"v=0\r\ns=mock-whip-answer\r\n");

    {
        let calls = app.mock.whip_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, stream_id);
        assert_eq!(
            calls[0].1.as_deref(),
            Some("Bearer liveion-test-secret")
        );
        assert_eq!(calls[0].2.as_deref(), Some("application/sdp"));
    }

    assert!(drain_events(&mut rx2).iter().any(|e| matches!(
        e,
        ChatEvent::StreamStarted(s) if s.stream_id == stream_id
    )));

    // Member pulls via WHEP without explicit ?stream_id
    let (whep_status, whep_headers, whep_body) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whep/{link}"),
        Some(&member_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\n",
    )
    .await;

    assert_eq!(whep_status, StatusCode::CREATED);
    let whep_loc = whep_headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(whep_loc.starts_with("/rtc/session/"));
    assert_ne!(whep_loc, whip_loc);
    assert_eq!(
        whep_headers.get(header::CONTENT_TYPE).unwrap(),
        "application/sdp"
    );
    assert_eq!(whep_headers.get(header::ETAG).unwrap(), "\"e1\"");
    let whep_links: Vec<&str> = whep_headers
        .get_all(header::LINK)
        .iter()
        .map(|v| v.to_str().unwrap())
        .collect();
    assert_eq!(
        whep_links,
        vec![
            "<stun:test:3478>; rel=\"ice-server\"",
            "<turn:turn.test:3478>; rel=\"ice-server\"",
        ]
    );
    assert_eq!(whep_body.as_ref(), b"v=0\r\ns=mock-whep-answer\r\n");

    // Member pulls via WHEP with explicit ?stream_id=...
    let (whep2_status, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whep/{link}?stream_id={stream_id}"),
        Some(&member_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(whep2_status, StatusCode::CREATED);

    // Unknown ?stream_id=... returns 404
    let (missing_status, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whep/{link}?stream_id=missing_stream"),
        Some(&member_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(missing_status, StatusCode::NOT_FOUND);

    assert_eq!(app.mock.whep_calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn test_obs_bearer_whip_succeeds_and_rejects_cross_room_or_reset_token() {
    let app = setup_test_app().await;
    let room_a = app.rooms.create_host_by(app.host_id, "RoomA".into()).await;
    let room_b = app
        .rooms
        .create_host_by(app.member_id, "RoomB".into())
        .await;
    let room_c = app.rooms.create_host_by(app.host_id, "RoomC".into()).await;

    let link_a = room_a.share_link();
    let link_b = room_b.share_link();
    let link_c = room_c.share_link();

    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, _rx2) = mpsc::channel(32);
    app.rooms.join_room(&link_a, app.host_id, tx1).await.unwrap();
    app.rooms
        .join_room(&link_a, app.member_id, tx2)
        .await
        .unwrap();

    let host_cookie = cookie_for(app.host_id, &app.config);
    let member_cookie = cookie_for(app.member_id, &app.config);

    // Obtain OBS Bearer Token for Room A
    let (cred_status, cred_body) = send_json(
        &app.router,
        Method::GET,
        &format!("/room/{link_a}/obs-credentials"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(cred_status, StatusCode::OK);
    let old_token = cred_body["payload"]["bearer_token"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Valid OBS token for Room A -> 201 Created on POST /rtc/whip/{room_a}
    let (ok_status, ok_headers, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_a}"),
        None,
        Some(&old_token),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(ok_status, StatusCode::CREATED);
    let old_proxy_loc = ok_headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(old_proxy_loc.starts_with("/rtc/session/"));

    // 2. Cross-room replay on Room B (different host) AND Room C (same host) -> 403 Forbidden
    let (replay_b_status, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_b}"),
        None,
        Some(&old_token),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(replay_b_status, StatusCode::FORBIDDEN);

    let (replay_c_status, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_c}"),
        None,
        Some(&old_token),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(replay_c_status, StatusCode::FORBIDDEN);

    // Wrong token types across channels (HTTP JWT in Bearer, OBS JWT in Cookie) -> 401
    let http_jwt = Jwt::http(app.host_id, app.config.jwt_exp_duration())
        .encode(&app.config.jwt_secret)
        .unwrap();
    let (bad_bearer_status, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_a}"),
        None,
        Some(&http_jwt),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(bad_bearer_status, StatusCode::UNAUTHORIZED);

    let obs_as_cookie = format!("token={old_token}");
    let (bad_cookie_status, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_a}"),
        Some(&obs_as_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(bad_cookie_status, StatusCode::UNAUTHORIZED);

    // 3. Reset OBS credentials -> invalidates old token on WHIP, PATCH, and DELETE
    let (reset_status, reset_body) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link_a}/obs-credentials/reset"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(reset_status, StatusCode::OK);
    let new_token = reset_body["payload"]["bearer_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(new_token, old_token);

    let (whip_after_reset, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_a}"),
        None,
        Some(&old_token),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert!(
        whip_after_reset == StatusCode::UNAUTHORIZED || whip_after_reset == StatusCode::FORBIDDEN,
        "expected 401/403 after reset, got {whip_after_reset}"
    );

    // Publish with new_token to verify old_token is rejected with 401/403 on live session PATCH & DELETE
    let (new_whip_status, new_whip_headers, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_a}"),
        None,
        Some(&new_token),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(new_whip_status, StatusCode::CREATED);
    let new_proxy_loc = new_whip_headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let (patch_old_tok, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &new_proxy_loc,
        None,
        Some(&old_token),
        Some("application/trickle-ice-sdpfrag"),
        Some("\"e1\""),
        b"a=candidate:1",
    )
    .await;
    assert!(
        patch_old_tok == StatusCode::UNAUTHORIZED || patch_old_tok == StatusCode::FORBIDDEN,
        "expected 401/403 for old token PATCH, got {patch_old_tok}"
    );

    let (delete_old_tok, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &new_proxy_loc,
        None,
        Some(&old_token),
        None,
        None,
        b"",
    )
    .await;
    assert!(
        delete_old_tok == StatusCode::UNAUTHORIZED || delete_old_tok == StatusCode::FORBIDDEN,
        "expected 401/403 for old token DELETE, got {delete_old_tok}"
    );

    // Torn-down old proxy session is gone (404) and new_token can PATCH & DELETE its own session
    let (old_loc_patch, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &old_proxy_loc,
        None,
        Some(&old_token),
        Some("application/trickle-ice-sdpfrag"),
        None,
        b"a=candidate:1",
    )
    .await;
    assert_eq!(old_loc_patch, StatusCode::NOT_FOUND);

    let (patch_new_tok, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &new_proxy_loc,
        None,
        Some(&new_token),
        Some("application/trickle-ice-sdpfrag"),
        Some("\"e1\""),
        b"a=candidate:1",
    )
    .await;
    assert_eq!(patch_new_tok, StatusCode::NO_CONTENT);

    // 4. Host transfer invalidates current OBS token on WHIP, PATCH, and DELETE
    let (transfer_status, _) = send_json(
        &app.router,
        Method::POST,
        "/room/transfer",
        Some(&host_cookie),
        Some(json!({ "room": link_a, "target_id": app.member_id })),
    )
    .await;
    assert_eq!(transfer_status, StatusCode::OK);

    let (whip_after_transfer, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_a}"),
        None,
        Some(&new_token),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert!(
        whip_after_transfer == StatusCode::UNAUTHORIZED
            || whip_after_transfer == StatusCode::FORBIDDEN
    );

    let (member_cred_status, member_cred_body) = send_json(
        &app.router,
        Method::GET,
        &format!("/room/{link_a}/obs-credentials"),
        Some(&member_cookie),
        None,
    )
    .await;
    assert_eq!(member_cred_status, StatusCode::OK);
    let new_host_token = member_cred_body["payload"]["bearer_token"]
        .as_str()
        .unwrap()
        .to_string();

    let (new_host_whip_status, new_host_headers, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link_a}"),
        None,
        Some(&new_host_token),
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(new_host_whip_status, StatusCode::CREATED);
    let new_host_loc = new_host_headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let (patch_stale_host, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &new_host_loc,
        None,
        Some(&new_token),
        Some("application/trickle-ice-sdpfrag"),
        None,
        b"a=candidate:1",
    )
    .await;
    assert!(
        patch_stale_host == StatusCode::UNAUTHORIZED || patch_stale_host == StatusCode::FORBIDDEN
    );

    let (delete_stale_host, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &new_host_loc,
        None,
        Some(&new_token),
        None,
        None,
        b"",
    )
    .await;
    assert!(
        delete_stale_host == StatusCode::UNAUTHORIZED
            || delete_stale_host == StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn test_non_host_whip_and_non_member_whep_rejected_with_403() {
    let app = setup_test_app().await;
    let room = app
        .rooms
        .create_host_by(app.host_id, "AuthRoom".into())
        .await;
    let link = room.share_link();

    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, _rx2) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    app.rooms
        .join_room(&link, app.member_id, tx2)
        .await
        .unwrap();

    let host_cookie = cookie_for(app.host_id, &app.config);
    let member_cookie = cookie_for(app.member_id, &app.config);
    let outsider_cookie = cookie_for(app.outsider_id, &app.config);

    // Unauthenticated requests -> 401
    let (unauth_whip, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link}"),
        None,
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(unauth_whip, StatusCode::UNAUTHORIZED);

    let (unauth_whep, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whep/{link}"),
        None,
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(unauth_whep, StatusCode::UNAUTHORIZED);

    // Room member who is NOT host -> 403 on WHIP
    let (member_whip, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link}"),
        Some(&member_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(member_whip, StatusCode::FORBIDDEN);

    // Host starts SFU stream so WHEP would otherwise have an active stream
    let (host_whip, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link}"),
        Some(&host_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(host_whip, StatusCode::CREATED);

    // Non-member outsider -> 403 on WHEP
    let (outsider_whep, _, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whep/{link}"),
        Some(&outsider_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(outsider_whep, StatusCode::FORBIDDEN);
    assert_eq!(app.mock.whep_calls.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn test_patch_and_delete_enforce_session_owner_and_delete_broadcasts_stream_ended() {
    let app = setup_test_app().await;
    let room = app
        .rooms
        .create_host_by(app.host_id, "SessionOwnerRoom".into())
        .await;
    let link = room.share_link();

    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, mut rx2) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    app.rooms
        .join_room(&link, app.member_id, tx2)
        .await
        .unwrap();

    let host_cookie = cookie_for(app.host_id, &app.config);
    let member_cookie = cookie_for(app.member_id, &app.config);

    // Create WHIP (host) and WHEP (member) sessions
    let (whip_status, whip_headers, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whip/{link}"),
        Some(&host_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(whip_status, StatusCode::CREATED);
    let whip_loc = whip_headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let (whep_status, whep_headers, _) = send_rtc(
        &app.router,
        Method::POST,
        &format!("/rtc/whep/{link}"),
        Some(&member_cookie),
        None,
        Some("application/sdp"),
        None,
        b"v=0\r\n",
    )
    .await;
    assert_eq!(whep_status, StatusCode::CREATED);
    let whep_loc = whep_headers
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let _ = drain_events(&mut rx2);

    // Unauthenticated or invalid-token PATCH/DELETE on unknown proxy session -> 401 (no existence oracle)
    let (unauth_missing_patch, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        "/rtc/session/nonexistent-proxy-id",
        None,
        None,
        Some("application/trickle-ice-sdpfrag"),
        None,
        b"a=candidate:1",
    )
    .await;
    assert_eq!(unauth_missing_patch, StatusCode::UNAUTHORIZED);

    let (unauth_missing_delete, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        "/rtc/session/nonexistent-proxy-id",
        None,
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(unauth_missing_delete, StatusCode::UNAUTHORIZED);

    let (bad_tok_missing_patch, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        "/rtc/session/nonexistent-proxy-id",
        None,
        Some("not-a-valid-jwt"),
        Some("application/trickle-ice-sdpfrag"),
        None,
        b"a=candidate:1",
    )
    .await;
    assert_eq!(bad_tok_missing_patch, StatusCode::UNAUTHORIZED);

    // Unknown proxy session -> 404 for authenticated callers
    let (missing_patch, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        "/rtc/session/nonexistent-proxy-id",
        Some(&host_cookie),
        None,
        Some("application/trickle-ice-sdpfrag"),
        None,
        b"a=candidate:1",
    )
    .await;
    assert_eq!(missing_patch, StatusCode::NOT_FOUND);

    let (missing_delete, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        "/rtc/session/nonexistent-proxy-id",
        Some(&host_cookie),
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(missing_delete, StatusCode::NOT_FOUND);

    // Unauthenticated PATCH/DELETE -> 401
    let (unauth_patch, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &whip_loc,
        None,
        None,
        Some("application/trickle-ice-sdpfrag"),
        None,
        b"a=candidate:1",
    )
    .await;
    assert_eq!(unauth_patch, StatusCode::UNAUTHORIZED);

    let (unauth_delete, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &whip_loc,
        None,
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(unauth_delete, StatusCode::UNAUTHORIZED);

    // Non-owner PATCH/DELETE rejected with 403
    let (member_patch_whip, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &whip_loc,
        Some(&member_cookie),
        None,
        Some("application/trickle-ice-sdpfrag"),
        Some("\"e1\""),
        b"a=candidate:1",
    )
    .await;
    assert_eq!(member_patch_whip, StatusCode::FORBIDDEN);

    let (member_del_whip, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &whip_loc,
        Some(&member_cookie),
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(member_del_whip, StatusCode::FORBIDDEN);

    let (host_patch_whep, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &whep_loc,
        Some(&host_cookie),
        None,
        Some("application/trickle-ice-sdpfrag"),
        Some("\"e1\""),
        b"a=candidate:1",
    )
    .await;
    assert_eq!(host_patch_whep, StatusCode::FORBIDDEN);

    let (host_del_whep, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &whep_loc,
        Some(&host_cookie),
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(host_del_whep, StatusCode::FORBIDDEN);

    // Owner PATCH forwards Content-Type, If-Match, and body
    let (ok_patch, patch_headers, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &whip_loc,
        Some(&host_cookie),
        None,
        Some("application/trickle-ice-sdpfrag"),
        Some("\"e1\""),
        b"a=candidate:1 1 udp 1 127.0.0.1 9999 typ host\r\n",
    )
    .await;
    assert_eq!(ok_patch, StatusCode::NO_CONTENT);
    assert_eq!(patch_headers.get(header::ETAG).unwrap(), "\"e2\"");
    {
        let patches = app.mock.patch_calls.lock().unwrap();
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].0, "whip-1");
        assert_eq!(
            patches[0].2.as_deref(),
            Some("application/trickle-ice-sdpfrag")
        );
        assert_eq!(patches[0].3.as_deref(), Some("\"e1\""));
        assert_eq!(
            patches[0].4,
            "a=candidate:1 1 udp 1 127.0.0.1 9999 typ host\r\n"
        );
    }

    // Viewer can PATCH & DELETE their own WHEP session without ending stream
    let (whep_patch, _, _) = send_rtc(
        &app.router,
        Method::PATCH,
        &whep_loc,
        Some(&member_cookie),
        None,
        Some("application/trickle-ice-sdpfrag"),
        Some("\"e1\""),
        b"a=candidate:2",
    )
    .await;
    assert_eq!(whep_patch, StatusCode::NO_CONTENT);

    let (whep_del, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &whep_loc,
        Some(&member_cookie),
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(whep_del, StatusCode::OK);
    assert!(room.has_active_streams());
    assert!(drain_events(&mut rx2).is_empty());

    // Host DELETE on WHIP session tears down stream and broadcasts StreamEnded
    let browser_sid = StreamSession::stream_id_for(&link, app.host_id, StreamSource::Browser);
    let (whip_del, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &whip_loc,
        Some(&host_cookie),
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(whip_del, StatusCode::OK);
    assert!(!room.has_active_streams());
    assert!(
        app.media
            .lookup_proxy_session(whip_loc.trim_start_matches("/rtc/session/"))
            .is_none()
    );
    assert!(drain_events(&mut rx2).iter().any(|e| matches!(
        e,
        ChatEvent::StreamEnded(se) if se.stream_id == browser_sid && se.reason == "publisher_closed"
    )));

    // Subsequent DELETE on deleted session -> 404
    let (del_again, _, _) = send_rtc(
        &app.router,
        Method::DELETE,
        &whip_loc,
        Some(&host_cookie),
        None,
        None,
        None,
        b"",
    )
    .await;
    assert_eq!(del_again, StatusCode::NOT_FOUND);
}
