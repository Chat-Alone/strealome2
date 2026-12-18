use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use strealome::config::AppConfig;
use strealome::controller::{
    AppState, Jwt, JwtAuthMethod, JwtDomain, ObsPublishClaims, build_router,
};
use strealome::model::chat::{Event as ChatEvent, Payload as ChatPayload, Signal as ChatSignal};
use strealome::model::user::UserModel;
use strealome::repository::{Repo, RepoConfig};
use strealome::service::media::{MediaService, StreamSession, StreamSource};
use strealome::service::room::Rooms;
use tokio::sync::mpsc;
use tower::ServiceExt;

const TEST_JWT_SECRET: &str = "test-http-api-secret";

struct TestApp {
    router: Router,
    rooms: Rooms,
    media: MediaService,
    config: Arc<AppConfig>,
    host_id: i32,
    viewer_id: i32,
}

async fn setup_test_app(max_cover_bytes: usize) -> TestApp {
    let config = Arc::new(AppConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        jwt_secret: TEST_JWT_SECRET.to_string(),
        jwt_exp_mins: 300,
        jwt_long_exp_days: 7,
        db_path: ":memory:".to_string(),
        liveion_internal_url: "http://127.0.0.1:9".to_string(),
        liveion_secret: None,
        public_stun_urls: "stun:stun.cloudflare.com:3478,stun:stun.miwifi.com:3478".to_string(),
        room_release_secs: 15,
        max_cover_bytes,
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
    repo.create(UserModel::new_user("viewer_user".to_string(), "pass1234".to_string()))
        .await;
    let host_id = repo
        .find_by_name("host_user")
        .await
        .unwrap()
        .unwrap()
        .id;
    let viewer_id = repo
        .find_by_name("viewer_user")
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
        viewer_id,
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
async fn test_transfer_rejects_non_host_with_403_and_allows_host_with_stream_teardown() {
    let app = setup_test_app(524_288).await;
    let room = app.rooms.create_host_by(app.host_id, "TransferRoom".into()).await;
    let link = room.share_link();

    let (tx1, mut rx1) = mpsc::channel(32);
    let (tx2, mut rx2) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    app.rooms.join_room(&link, app.viewer_id, tx2).await.unwrap();

    let (sid, _) = app
        .media
        .start_browser_stream(
            &link,
            app.host_id,
            strealome::service::media::TransportPreference::P2pOnly,
        )
        .await
        .unwrap();
    let _ = drain_events(&mut rx1);
    let _ = drain_events(&mut rx2);

    // Non-host transfer attempt -> 403 Forbidden
    let viewer_cookie = cookie_for(app.viewer_id, &app.config);
    let (status, _) = send_json(
        &app.router,
        Method::POST,
        "/room/transfer",
        Some(&viewer_cookie),
        Some(json!({ "room": link, "target_id": app.viewer_id })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(room.host_id(), app.host_id);
    assert!(room.has_active_streams());

    // Host transfers ownership -> 200, bumps obs_token_version, tears down active stream
    let ver_before = room.obs_token_version();
    let host_cookie = cookie_for(app.host_id, &app.config);
    let (status, body) = send_json(
        &app.router,
        Method::POST,
        "/room/transfer",
        Some(&host_cookie),
        Some(json!({ "room": link, "target_id": app.viewer_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], json!(true));
    assert_eq!(room.host_id(), app.viewer_id);
    assert!(room.obs_token_version() > ver_before);
    assert!(!room.has_active_streams());

    let host_events = drain_events(&mut rx1);
    assert!(host_events.iter().any(|e| matches!(
        e,
        ChatEvent::StreamEnded(se) if se.stream_id == sid && se.reason == "host_transferred"
    )));
    assert!(host_events.iter().any(|e| matches!(
        e,
        ChatEvent::RtcForceStop(fs) if fs.stream_id == sid && fs.reason == "host_transferred"
    )));
    assert!(host_events.iter().any(|e| matches!(
        e,
        ChatEvent::Transfer(t) if t.host_id == app.viewer_id
    )));
}

#[tokio::test]
async fn test_cover_upload_magic_bytes_size_limit_and_etag_304() {
    let app = setup_test_app(1024).await;
    let room = app.rooms.create_host_by(app.host_id, "CoverRoom".into()).await;
    let link = room.share_link();

    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, mut rx2) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    app.rooms.join_room(&link, app.viewer_id, tx2).await.unwrap();
    let _ = drain_events(&mut rx2);

    let host_cookie = cookie_for(app.host_id, &app.config);
    let viewer_cookie = cookie_for(app.viewer_id, &app.config);
    let valid_png: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
    ];

    // 1. Unauthenticated PUT -> 401
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .body(Body::from(valid_png.clone()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Non-host PUT -> 403
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(valid_png.clone()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 3. Spoofed MIME (<script>alert(1)</script> claiming image/png) -> 415
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &host_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from("<script>alert(1)</script>"))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 4. Oversized payload (> max_cover_bytes and > max_cover_bytes + 4096) -> 413
    let mut oversized = valid_png.clone();
    oversized.resize(1025, 0xAA);
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &host_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(oversized))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let mut very_oversized = valid_png.clone();
    very_oversized.resize(10_000, 0xBB);
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &host_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(very_oversized))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 5. Valid PNG upload -> 200 & broadcasts room_cover_updated
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &host_cookie)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(valid_png.clone()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let put_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let put_json: Value = serde_json::from_slice(&put_bytes).unwrap();
    assert_eq!(put_json["success"], json!(true));
    let cover_url = put_json["payload"]["cover_url"].as_str().unwrap().to_string();
    assert!(cover_url.starts_with(&format!("/room/{link}/cover?v=")));

    let viewer_events = drain_events(&mut rx2);
    assert!(viewer_events.iter().any(|e| matches!(
        e,
        ChatEvent::RoomCoverUpdated(c) if c.cover_url.as_deref() == Some(cover_url.as_str())
    )));

    // 6. GET returns 200 with sniffed MIME, nosniff, ETag, Cache-Control
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/png"
    );
    assert_eq!(
        resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    let etag = resp
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cache_ctrl = resp
        .headers()
        .get(header::CACHE_CONTROL)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cache_ctrl.contains("private"));
    let got_body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(got_body.as_ref(), valid_png.as_slice());

    // 7. GET with If-None-Match (quoted and unquoted) -> 304 Not Modified
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .header(header::IF_NONE_MATCH, &etag)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);

    let unquoted_etag = etag.trim_matches('"');
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .header(header::IF_NONE_MATCH, unquoted_etag)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);

    // Non-matching If-None-Match returns 200
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .header(header::IF_NONE_MATCH, "\"stale-etag\"")
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 8. Valid JPEG and WebP sniffed properly even with mismatched Content-Type
    let valid_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &host_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(Body::from(valid_jpeg))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.headers().get(header::CONTENT_TYPE).unwrap(), "image/jpeg");

    let valid_webp = b"RIFF\x24\x00\x00\x00WEBPVP8 ".to_vec();
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &host_cookie)
        .body(Body::from(valid_webp))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.headers().get(header::CONTENT_TYPE).unwrap(), "image/webp");
    let _ = drain_events(&mut rx2);

    // 9. Non-host DELETE -> 403; Host DELETE -> 200 & broadcasts null; subsequent GET -> 404
    let (status, _) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/room/{link}/cover"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, del_body) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/room/{link}/cover"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(del_body["success"], json!(true));
    assert!(drain_events(&mut rx2).iter().any(|e| matches!(
        e,
        ChatEvent::RoomCoverUpdated(c) if c.cover_url.is_none()
    )));

    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &viewer_cookie)
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_obs_credentials_issue_and_reset_invalidates_old_token() {
    let app = setup_test_app(524_288).await;
    let room = app.rooms.create_host_by(app.host_id, "ObsRoom".into()).await;
    let link = room.share_link();

    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, mut rx2) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    app.rooms.join_room(&link, app.viewer_id, tx2).await.unwrap();
    let _ = drain_events(&mut rx2);

    let host_cookie = cookie_for(app.host_id, &app.config);
    let viewer_cookie = cookie_for(app.viewer_id, &app.config);

    // Non-host denied on GET & POST reset
    let (status, _) = send_json(
        &app.router,
        Method::GET,
        &format!("/room/{link}/obs-credentials"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/obs-credentials/reset"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Host gets credentials
    let (status, body) = send_json(
        &app.router,
        Method::GET,
        &format!("/room/{link}/obs-credentials"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["success"], json!(true));
    let payload = &body["payload"];
    assert_eq!(payload["whip_url"], json!(format!("/rtc/whip/{link}")));
    let old_token = payload["bearer_token"].as_str().unwrap().to_string();
    let expires_at_str = payload["expires_at"].as_str().unwrap();
    let expires_at = DateTime::parse_from_rfc3339(expires_at_str).unwrap();
    assert!(expires_at.with_timezone(&Utc) > Utc::now());

    let old_claims = ObsPublishClaims::decode(&old_token, &app.config.jwt_secret).unwrap();
    assert!(old_claims.verify_for_room(&link, app.host_id, room.obs_token_version()));
    assert!(!old_claims.verify_for_room("other_room", app.host_id, room.obs_token_version()));
    assert!(!old_claims.verify_for_room(&link, app.viewer_id, room.obs_token_version()));

    // Simulate active OBS stream in room
    let obs_sid = StreamSession::stream_id_for(&link, app.host_id, StreamSource::Obs);
    room.streams()
        .insert(obs_sid.clone(), StreamSession::new_obs(obs_sid.clone(), app.host_id, None));

    // Reset invalidates old token & tears down active OBS stream
    let (status, reset_body) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/obs-credentials/reset"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let new_token = reset_body["payload"]["bearer_token"].as_str().unwrap();
    assert_ne!(new_token, old_token);

    assert!(!old_claims.verify_for_room(&link, app.host_id, room.obs_token_version()));
    let new_claims = ObsPublishClaims::decode(new_token, &app.config.jwt_secret).unwrap();
    assert!(new_claims.verify_for_room(&link, app.host_id, room.obs_token_version()));
    assert!(!room.has_active_streams());
    assert!(drain_events(&mut rx2).iter().any(|e| matches!(
        e,
        ChatEvent::StreamEnded(se) if se.stream_id == obs_sid && se.reason == "token_reset"
    )));
}

#[tokio::test]
async fn test_room_detail_includes_is_live_cover_url_streams_and_ice_servers() {
    let app = setup_test_app(524_288).await;
    let room = app.rooms.create_host_by(app.host_id, "DetailRoom".into()).await;
    let link = room.share_link();

    let (tx1, _rx1) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    let host_cookie = cookie_for(app.host_id, &app.config);

    // Offline state
    let (status, detail_body) = send_json(
        &app.router,
        Method::GET,
        &format!("/room/detail?room={link}"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let detail = &detail_body["payload"];
    assert_eq!(detail["is_live"], json!(false));
    assert!(detail["cover_url"].is_null());
    assert_eq!(detail["streams"], json!([]));
    assert_eq!(detail["ice_servers"].as_array().unwrap().len(), 2);

    // /room/my omits ice_servers
    let (status, my_body) =
        send_json(&app.router, Method::GET, "/room/my", Some(&host_cookie), None).await;
    assert_eq!(status, StatusCode::OK);
    let my_room = &my_body["payload"]["related_rooms"][0];
    assert!(my_room.get("ice_servers").is_none());
    assert_eq!(my_room["is_live"], json!(false));

    // Upload cover and start stream
    let valid_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x01];
    let req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/room/{link}/cover"))
        .header(header::COOKIE, &host_cookie)
        .body(Body::from(valid_png))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (sid, _) = app
        .media
        .start_browser_stream(
            &link,
            app.host_id,
            strealome::service::media::TransportPreference::Auto { p2p_max_viewers: 3 },
        )
        .await
        .unwrap();

    let (status, detail_live) = send_json(
        &app.router,
        Method::GET,
        &format!("/room/detail?room={link}"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let live_payload = &detail_live["payload"];
    assert_eq!(live_payload["is_live"], json!(true));
    assert!(live_payload["cover_url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("/room/{link}/cover?v=")));
    let streams = live_payload["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0]["stream_id"], json!(sid));
    assert_eq!(streams[0]["publisher_id"], json!(app.host_id));
    assert_eq!(streams[0]["source"], json!("browser"));
    assert_eq!(streams[0]["transport_mode"], json!("p2p"));
}

#[tokio::test]
async fn test_stream_start_preference_stop_endpoints() {
    let app = setup_test_app(524_288).await;
    let room = app.rooms.create_host_by(app.host_id, "StreamRoom".into()).await;
    let link = room.share_link();

    let (tx1, mut rx1) = mpsc::channel(32);
    let (tx2, mut rx2) = mpsc::channel(32);
    app.rooms.join_room(&link, app.host_id, tx1).await.unwrap();
    app.rooms.join_room(&link, app.viewer_id, tx2).await.unwrap();
    let _ = drain_events(&mut rx1);
    let _ = drain_events(&mut rx2);

    let host_cookie = cookie_for(app.host_id, &app.config);
    let viewer_cookie = cookie_for(app.viewer_id, &app.config);

    // Non-host rejected on start
    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/start"),
        Some(&viewer_cookie),
        Some(json!({ "preference": "auto", "p2p_max_viewers": 3 })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Invalid preference or out-of-range p2p_max_viewers -> 400
    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/start"),
        Some(&host_cookie),
        Some(json!({ "preference": "auto", "p2p_max_viewers": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/start"),
        Some(&host_cookie),
        Some(json!({ "preference": "bogus" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Host starts browser stream in auto mode -> p2p
    let (status, start_body) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/start"),
        Some(&host_cookie),
        Some(json!({ "preference": "auto", "p2p_max_viewers": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stream_id = start_body["payload"]["stream_id"].as_str().unwrap().to_string();
    assert_eq!(start_body["payload"]["transport_mode"], json!("p2p"));
    assert_eq!(
        start_body["payload"]["whip_url"],
        json!(format!("/rtc/whip/{link}"))
    );
    assert!(drain_events(&mut rx2).iter().any(|e| matches!(
        e,
        ChatEvent::StreamStarted(s) if s.stream_id == stream_id
    )));
    let _ = drain_events(&mut rx1);

    // Non-host rejected on preference & stop
    let (status, _) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/room/{link}/stream/{stream_id}/preference"),
        Some(&viewer_cookie),
        Some(json!({ "preference": "sfu" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/stop"),
        Some(&viewer_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Host updates preference to sfu -> triggers RtcPrepareSfu unicast
    let (status, _) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/room/{link}/stream/{stream_id}/preference"),
        Some(&host_cookie),
        Some(json!({ "preference": "sfu" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(drain_events(&mut rx1).iter().any(|e| matches!(
        e,
        ChatEvent::RtcPrepareSfu(p) if p.stream_id == stream_id && p.reason == "host_preference"
    )));

    // Host stops stream (empty body) -> 200, broadcasts stream_ended
    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/stop"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!room.has_active_streams());
    assert!(drain_events(&mut rx2).iter().any(|e| matches!(
        e,
        ChatEvent::StreamEnded(se) if se.stream_id == stream_id && se.reason == "host_stopped"
    )));

    // Stopping again when no active stream -> 404
    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/stop"),
        Some(&host_cookie),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Updating preference on nonexistent stream -> 404
    let (status, _) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/room/{link}/stream/missing_stream/preference"),
        Some(&host_cookie),
        Some(json!({ "preference": "p2p" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Updating preference on OBS stream -> 400; stopping with explicit stream_id -> 200
    let obs_sid = StreamSession::stream_id_for(&link, app.host_id, StreamSource::Obs);
    room.streams()
        .insert(obs_sid.clone(), StreamSession::new_obs(obs_sid.clone(), app.host_id, None));

    let (status, _) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/room/{link}/stream/{obs_sid}/preference"),
        Some(&host_cookie),
        Some(json!({ "preference": "p2p" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/room/{link}/stream/stop"))
        .header(header::COOKIE, &host_cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{bad"))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let (status, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/room/{link}/stream/stop"),
        Some(&host_cookie),
        Some(json!({ "stream_id": obs_sid })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!room.has_active_streams());
}
