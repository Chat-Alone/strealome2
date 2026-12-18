pub mod client;
pub mod sse;
pub mod state_machine;
pub mod types;

#[allow(unused_imports)]
pub use crate::config::IceServerConfig;
#[allow(unused_imports)]
pub use state_machine::{MediaError, MediaService, ProxyRole, ProxySession, UpstreamResponse};
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::body::Bytes;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::{get, patch, post};
    use axum::Router;
    use tokio::net::TcpListener;
    use tokio::sync::{Notify, mpsc};

    use crate::config::AppConfig;
    use crate::model::chat::{Event as ChatEvent, Payload as ChatPayload, Signal as ChatSignal};
    use crate::service::room::Rooms;

    #[derive(Clone, Default)]
    struct MockLiveion {
        expected_secret: Option<String>,
        seq: Arc<AtomicUsize>,
        fail_next_whip: Arc<AtomicBool>,
        whip_entered: Option<Arc<Notify>>,
        whip_release: Option<Arc<Notify>>,
        whep_entered: Option<Arc<Notify>>,
        whep_release: Option<Arc<Notify>>,
        delete_entered: Option<Arc<Notify>>,
        delete_release: Option<Arc<Notify>>,
        whip_calls: Arc<Mutex<Vec<(String, Option<String>, String)>>>,
        whep_calls: Arc<Mutex<Vec<(String, Option<String>, String)>>>,
        patch_calls: Arc<Mutex<Vec<(String, Option<String>, Option<String>, String)>>>,
        delete_calls: Arc<Mutex<Vec<(String, Option<String>)>>>,
        sse_frames: Arc<Mutex<Vec<String>>>,
    }

    impl MockLiveion {
        fn with_secret(secret: Option<&str>) -> Self {
            Self {
                expected_secret: secret.map(str::to_string),
                ..Default::default()
            }
        }

        fn check_auth(&self, headers: &HeaderMap) -> bool {
            let auth = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok());
            match &self.expected_secret {
                Some(sec) if !sec.is_empty() => auth == Some(&format!("Bearer {sec}")),
                _ => true,
            }
        }
    }

    async fn mock_whip(
        State(mock): State<MockLiveion>,
        Path(stream_id): Path<String>,
        headers: HeaderMap,
        body: Bytes,
    ) -> impl IntoResponse {
        if !mock.check_auth(&headers) {
            return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Bytes::new()).into_response();
        }
        if let Some(entered) = &mock.whip_entered {
            entered.notify_one();
        }
        if let Some(release) = &mock.whip_release {
            release.notified().await;
        }
        if mock.fail_next_whip.swap(false, Ordering::SeqCst) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                HeaderMap::new(),
                Bytes::from_static(b"mock whip error"),
            )
                .into_response();
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        mock.whip_calls.lock().unwrap().push((
            stream_id,
            auth,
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
        resp_headers.insert(
            header::ETAG,
            HeaderValue::from_str(&format!("\"whip-{id}\"")).unwrap(),
        );
        resp_headers.append(
            header::LINK,
            HeaderValue::from_static("<stun:test1:3478>; rel=\"ice-server\""),
        );
        resp_headers.append(
            header::LINK,
            HeaderValue::from_static("<stun:test2:3478>; rel=\"ice-server\""),
        );
        (
            StatusCode::CREATED,
            resp_headers,
            Bytes::from_static(b"v=0\r\ns=answer-whip\r\n"),
        )
            .into_response()
    }

    async fn mock_whep(
        State(mock): State<MockLiveion>,
        Path(stream_id): Path<String>,
        headers: HeaderMap,
        body: Bytes,
    ) -> impl IntoResponse {
        if !mock.check_auth(&headers) {
            return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Bytes::new()).into_response();
        }
        if let Some(entered) = &mock.whep_entered {
            entered.notify_one();
        }
        if let Some(release) = &mock.whep_release {
            release.notified().await;
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        mock.whep_calls.lock().unwrap().push((
            stream_id,
            auth,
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
        resp_headers.insert(
            header::ETAG,
            HeaderValue::from_str(&format!("\"whep-{id}\"")).unwrap(),
        );
        resp_headers.append(
            header::LINK,
            HeaderValue::from_static("<stun:test1:3478>; rel=\"ice-server\""),
        );
        (
            StatusCode::CREATED,
            resp_headers,
            Bytes::from_static(b"v=0\r\ns=answer-whep\r\n"),
        )
            .into_response()
    }

    async fn mock_patch_session(
        State(mock): State<MockLiveion>,
        Path(session_id): Path<String>,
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
        let if_match = headers
            .get(header::IF_MATCH)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        mock.patch_calls.lock().unwrap().push((
            session_id,
            auth,
            if_match,
            String::from_utf8_lossy(&body).into_owned(),
        ));
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(header::ETAG, HeaderValue::from_static("\"patched-1\""));
        (StatusCode::NO_CONTENT, resp_headers).into_response()
    }

    async fn mock_delete_session(
        State(mock): State<MockLiveion>,
        Path(session_id): Path<String>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        if !mock.check_auth(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if let Some(entered) = &mock.delete_entered {
            entered.notify_one();
        }
        if let Some(release) = &mock.delete_release {
            release.notified().await;
        }
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        mock.delete_calls.lock().unwrap().push((session_id, auth));
        StatusCode::OK.into_response()
    }

    async fn mock_sse_streams(
        State(mock): State<MockLiveion>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        if !mock.check_auth(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let frames = mock.sse_frames.lock().unwrap().clone();
        let stream = futures::stream::iter(frames.into_iter().map(|frame| {
            Ok::<Bytes, std::convert::Infallible>(Bytes::from(frame))
        }));
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        (
            StatusCode::OK,
            resp_headers,
            axum::body::Body::from_stream(stream),
        )
            .into_response()
    }

    async fn spawn_mock_liveion(mock: MockLiveion) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route("/whip/{stream_id}", post(mock_whip))
            .route("/whep/{stream_id}", post(mock_whep))
            .route(
                "/session/{session_id}",
                patch(mock_patch_session).delete(mock_delete_session),
            )
            .route("/api/sse/streams", get(mock_sse_streams))
            .with_state(mock);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), handle)
    }

    fn test_config(liveion_url: String, liveion_secret: Option<&str>) -> Arc<AppConfig> {
        Arc::new(AppConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            jwt_secret: "test-jwt-secret".to_string(),
            jwt_exp_mins: 300,
            jwt_long_exp_days: 7,
            db_path: ":memory:".to_string(),
            liveion_internal_url: liveion_url,
            liveion_secret: liveion_secret.map(str::to_string),
            public_stun_urls: "stun:stun.cloudflare.com:3478".to_string(),
            room_release_secs: 1,
            max_cover_bytes: 524_288,
            obs_token_exp_hours: 24,
        })
    }

    fn drain_events(rx: &mut mpsc::Receiver<Arc<ChatSignal>>) -> Vec<ChatEvent> {
        let mut out = Vec::new();
        while let Ok(sig) = rx.try_recv() {
            if let ChatPayload::Event(ev) = sig.payload() {
                out.push(ev.clone());
            }
        }
        out
    }

    #[tokio::test]
    async fn test_auto_mode_starts_p2p_and_upgrades_on_threshold_then_recovers_after_hysteresis() {
        let mock = MockLiveion::with_secret(Some("liveion-secret"));
        let (base_url, server_handle) = spawn_mock_liveion(mock.clone()).await;
        let cfg = test_config(base_url, Some("liveion-secret"));
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(1),
            Duration::from_millis(150),
            Duration::from_secs(3),
        );

        let room = rooms.create_host_by(1, "AutoRoom".into()).await;
        let link = room.share_link();
        let (tx1, mut rx1) = mpsc::channel(64);
        let (tx2, mut rx2) = mpsc::channel(64);
        let (tx3, mut rx3) = mpsc::channel(64);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        let _ = drain_events(&mut rx1);
        let _ = drain_events(&mut rx2);

        // 1. Host (1) + Viewer (2), p2p_max_viewers = 1 -> P2p
        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 1 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);

        let evs1 = drain_events(&mut rx1);
        assert!(evs1.iter().any(|e| matches!(
            e,
            ChatEvent::StreamStarted(s) if s.stream_id == sid && s.transport_mode == TransportMode::P2p
        )));

        // 2. Viewer (3) joins -> on_viewer_joined sends RtcPrepareSfu to host 1, sets switching_to_sfu = true
        rooms.join_room(&link, 3, tx3).await.unwrap();
        let _ = drain_events(&mut rx3);
        let _ = drain_events(&mut rx2);
        let _ = drain_events(&mut rx1);
        media.on_viewer_joined(&link, 3).await;

        let host_evs = drain_events(&mut rx1);
        assert!(host_evs.iter().any(|e| matches!(
            e,
            ChatEvent::RtcPrepareSfu(p) if p.stream_id == sid && p.reason == "threshold" && p.whip_url == format!("/rtc/whip/{link}")
        )));
        assert!(drain_events(&mut rx2).is_empty());
        assert!(room.streams().get(&sid).unwrap().switching_to_sfu);

        // 3. Mock liveion accepts POST /whip/{sid} -> proxy_whip transitions stream to Sfu & broadcasts StreamModeChanged("sfu")
        let whip_resp = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n"),
                "application/sdp",
            )
            .await
            .unwrap();
        assert_eq!(whip_resp.status, reqwest::StatusCode::CREATED);
        let proxy_loc = whip_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.clone())
            .unwrap();
        assert!(proxy_loc.starts_with("/rtc/session/"));
        let link_count = whip_resp
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("link"))
            .count();
        assert_eq!(link_count, 2);

        let session = room.streams().get(&sid).unwrap().clone();
        assert_eq!(session.transport_mode, TransportMode::Sfu);
        assert!(!session.switching_to_sfu);
        assert!(session.liveion_resource.is_some());

        let evs2 = drain_events(&mut rx2);
        assert!(evs2.iter().any(|e| matches!(
            e,
            ChatEvent::StreamModeChanged(m) if m.stream_id == sid && m.transport_mode == TransportMode::Sfu
        )));
        let _ = drain_events(&mut rx1);
        let _ = drain_events(&mut rx3);

        // 4. Viewer (3) leaves -> on_viewer_left waits 150ms -> broadcasts StreamModeChanged("p2p")
        rooms.leave_room(&link, 3).await.unwrap();
        media.on_viewer_left(&link, 3).await;

        // Still Sfu immediately before hysteresis expires
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::Sfu
        );

        tokio::time::sleep(Duration::from_millis(230)).await;
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::P2p
        );
        let recovered_evs = drain_events(&mut rx2);
        assert!(recovered_evs.iter().any(|e| matches!(
            e,
            ChatEvent::StreamModeChanged(m) if m.stream_id == sid && m.transport_mode == TransportMode::P2p && m.reason == "viewer_recovered"
        )));

        // Host closes old WHIP session after SFU -> P2P switchback -> P2P stream must stay alive
        let proxy_id = proxy_loc.trim_start_matches("/rtc/session/");
        let del_resp = media.proxy_session_delete(proxy_id, 1, None).await.unwrap();
        assert!(del_resp.status.is_success());
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::P2p
        );
        assert!(!drain_events(&mut rx2)
            .iter()
            .any(|e| matches!(e, ChatEvent::StreamEnded(_))));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_p2p_failed_viewer_blocks_hysteresis_until_that_viewer_leaves() {
        let mock = MockLiveion::with_secret(None);
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;
        let cfg = test_config(base_url, None);
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(1),
            Duration::from_millis(120),
            Duration::from_secs(3),
        );

        let room = rooms.create_host_by(1, "FailRoom".into()).await;
        let link = room.share_link();
        let (tx1, mut rx1) = mpsc::channel(64);
        let (tx2, _rx2) = mpsc::channel(64);
        let (tx3, _rx3) = mpsc::channel(64);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        let _ = drain_events(&mut rx1);

        // 1. Auto(p2p_max_viewers=3), host 1 + viewer 2 -> P2p
        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 3 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);
        let _ = drain_events(&mut rx1);

        // 2. on_p2p_failed(viewer=2) -> triggers RtcPrepareSfu; mock liveion WHIP succeeds -> Sfu
        media.on_p2p_failed(&link, &sid, 2, "ice_timeout").await;
        let host_evs = drain_events(&mut rx1);
        assert!(host_evs.iter().any(|e| matches!(
            e,
            ChatEvent::RtcPrepareSfu(p) if p.stream_id == sid && p.reason == "ice_fallback"
        )));
        assert!(room.streams().get(&sid).unwrap().p2p_failed_viewers.contains(&2));

        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0\r\n"),
                "application/sdp",
            )
            .await
            .unwrap();
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::Sfu
        );

        // 3. Viewer 3 joins & leaves (viewer_count=1 <= 3, but viewer 2 is still in p2p_failed_viewers) -> stays Sfu after hysteresis
        rooms.join_room(&link, 3, tx3).await.unwrap();
        media.on_viewer_joined(&link, 3).await;
        rooms.leave_room(&link, 3).await.unwrap();
        media.on_viewer_left(&link, 3).await;

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::Sfu
        );

        // 4. Viewer 2 leaves -> cleared from p2p_failed_viewers -> switches back to P2p after hysteresis
        rooms.leave_room(&link, 2).await.unwrap();
        media.on_viewer_left(&link, 2).await;

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !room
                .streams()
                .get(&sid)
                .unwrap()
                .p2p_failed_viewers
                .contains(&2)
        );
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::P2p
        );

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_sfu_cutover_timeout_resets_switching_flag() {
        let cfg = test_config("http://127.0.0.1:9".to_string(), None);
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_millis(100),
            Duration::from_secs(15),
            Duration::from_secs(3),
        );

        let room = rooms.create_host_by(1, "TimeoutRoom".into()).await;
        let link = room.share_link();
        let (tx1, mut rx1) = mpsc::channel(32);
        let (tx2, _rx2) = mpsc::channel(32);
        let (tx3, _rx3) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        let _ = drain_events(&mut rx1);

        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 1 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);

        rooms.join_room(&link, 3, tx3).await.unwrap();
        media.on_viewer_joined(&link, 3).await;
        assert!(room.streams().get(&sid).unwrap().switching_to_sfu);

        // Wait past 100ms cutover timeout without calling proxy_whip
        tokio::time::sleep(Duration::from_millis(170)).await;
        let sess = room.streams().get(&sid).unwrap();
        assert!(!sess.switching_to_sfu);
        assert_eq!(sess.transport_mode, TransportMode::P2p);
    }

    #[tokio::test]
    async fn test_sse_reconciler_honors_grace_period_and_cleans_stale_obs_stream() {
        let mock = MockLiveion::with_secret(Some("obs-sec"));
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;
        let cfg = test_config(base_url, Some("obs-sec"));
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(10),
            Duration::from_secs(15),
            Duration::from_millis(150),
        );

        let room = rooms.create_host_by(1, "ObsGrace".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        let _ = drain_events(&mut rx2);

        let whip_resp = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(room.obs_token_version()),
                Bytes::from_static(b"v=0\r\n"),
                "application/sdp",
            )
            .await
            .unwrap();
        let proxy_loc = whip_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.clone())
            .unwrap();
        let proxy_id = proxy_loc.trim_start_matches("/rtc/session/").to_string();
        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        assert!(media.lookup_proxy_session(&proxy_id).is_some());

        // Host 1 closes browser tab while OBS stream is active -> host_id retained at 1
        rooms.leave_room(&link, 1).await.unwrap();
        assert_eq!(room.host_id(), 1);
        let _ = drain_events(&mut rx2);

        // Immediately call reconcile_sse_snapshot(&HashSet::new()) -> stream MUST survive (within grace window)
        media.reconcile_sse_snapshot(&HashSet::new()).await;
        assert!(room.has_active_streams());
        assert!(media.lookup_proxy_session(&proxy_id).is_some());
        assert_eq!(room.host_id(), 1);

        // Sleep past 150ms grace window, call reconcile_sse_snapshot(&HashSet::new()) -> stream removed,
        // stream_ended broadcast, proxy_session cleaned, deferred host transfer runs to viewer 2
        tokio::time::sleep(Duration::from_millis(200)).await;
        media.reconcile_sse_snapshot(&HashSet::new()).await;

        assert!(!room.has_active_streams());
        assert!(media.lookup_proxy_session(&proxy_id).is_none());
        assert_eq!(room.host_id(), 2);

        let evs2 = drain_events(&mut rx2);
        assert!(evs2.iter().any(|e| matches!(
            e,
            ChatEvent::StreamEnded(se) if se.stream_id == sid && se.reason == "source_disconnected"
        )));
        assert!(evs2.iter().any(|e| matches!(
            e,
            ChatEvent::Transfer(t) if t.host_id == 2
        )));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_stop_stream_handles_browser_and_obs_and_triggers_post_ended_check() {
        let mock = MockLiveion::with_secret(Some("sec"));
        let (base_url, server_handle) = spawn_mock_liveion(mock.clone()).await;
        let cfg = test_config(base_url, Some("sec"));
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(1),
            Duration::from_millis(100),
            Duration::from_secs(3),
        );

        let room = rooms.create_host_by(1, "StopRoom".into()).await;
        let link = room.share_link();
        let (tx1, mut rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        let _ = drain_events(&mut rx1);
        let _ = drain_events(&mut rx2);

        // 1. Browser SFU stream stopped via stop_stream -> kills liveion resource & proxy sessions
        let (browser_sid, browser_mode) = media
            .start_browser_stream(&link, 1, TransportPreference::ForceSfu)
            .await
            .unwrap();
        assert_eq!(browser_mode, TransportMode::Sfu);
        // No StreamStarted broadcast yet before WHIP completes
        assert!(drain_events(&mut rx2).is_empty());

        let whip_resp = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0\r\n"),
                "application/sdp",
            )
            .await
            .unwrap();
        let proxy_id = whip_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .unwrap()
            .1
            .trim_start_matches("/rtc/session/")
            .to_string();
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamStarted(s) if s.stream_id == browser_sid && s.transport_mode == TransportMode::Sfu
        )));

        media
            .stop_stream(&link, &browser_sid, "host_stopped")
            .await
            .unwrap();
        assert!(!room.has_active_streams());
        assert!(media.lookup_proxy_session(&proxy_id).is_none());
        assert_eq!(mock.delete_calls.lock().unwrap().len(), 1);
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamEnded(se) if se.stream_id == browser_sid && se.reason == "host_stopped"
        )));

        // Stopping a nonexistent stream returns NotFound
        assert!(matches!(
            media.stop_stream(&link, &browser_sid, "host_stopped").await,
            Err(MediaError::NotFound(_))
        ));

        // 2. OBS stream stopped while host is offline -> triggers deferred host transfer
        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(room.obs_token_version()),
                Bytes::from_static(b"v=0\r\n"),
                "application/sdp",
            )
            .await
            .unwrap();
        let obs_sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        rooms.leave_room(&link, 1).await.unwrap();
        assert_eq!(room.host_id(), 1);
        let _ = drain_events(&mut rx2);

        media
            .stop_stream(&link, &obs_sid, "token_reset")
            .await
            .unwrap();
        assert!(!room.has_active_streams());
        assert_eq!(room.host_id(), 2);
        assert_eq!(mock.delete_calls.lock().unwrap().len(), 2);
        let evs2 = drain_events(&mut rx2);
        assert!(evs2.iter().any(|e| matches!(
            e,
            ChatEvent::StreamEnded(se) if se.stream_id == obs_sid && se.reason == "token_reset"
        )));
        assert!(evs2.iter().any(|e| matches!(
            e,
            ChatEvent::Transfer(t) if t.host_id == 2
        )));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_proxy_whep_patch_delete_and_auth_enforcement() {
        let mock = MockLiveion::with_secret(Some("live-sec"));
        let (base_url, server_handle) = spawn_mock_liveion(mock.clone()).await;
        let cfg = test_config(base_url, Some("live-sec"));
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));
        let media = MediaService::new(cfg, rooms.clone());

        let room = rooms.create_host_by(1, "ProxyRoom".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        // P2P stream cannot be pulled via WHEP
        let (p2p_sid, _) = media
            .start_browser_stream(&link, 1, TransportPreference::P2pOnly)
            .await
            .unwrap();
        assert!(matches!(
            media
                .proxy_whep(&link, 2, Some(&p2p_sid), Bytes::from_static(b"v=0"), "application/sdp")
                .await,
            Err(MediaError::NotFound(_))
        ));

        // Non-member rejected on WHEP
        assert!(matches!(
            media
                .proxy_whep(&link, 99, None, Bytes::from_static(b"v=0"), "application/sdp")
                .await,
            Err(MediaError::Room(crate::service::room::RoomError::UserNotInRoom))
        ));

        // Start OBS stream via WHIP
        let ver = room.obs_token_version();
        let whip_resp = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(ver),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        let whip_proxy_id = whip_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .unwrap()
            .1
            .trim_start_matches("/rtc/session/")
            .to_string();

        // Viewer 2 pulls via WHEP
        let whep_resp = media
            .proxy_whep(&link, 2, None, Bytes::from_static(b"v=0"), "application/sdp")
            .await
            .unwrap();
        assert_eq!(whep_resp.status, reqwest::StatusCode::CREATED);
        let whep_proxy_id = whep_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .unwrap()
            .1
            .trim_start_matches("/rtc/session/")
            .to_string();
        assert!(whep_resp
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("etag") && v.contains("whep")));

        // Viewer 2 cannot PATCH/DELETE host's WHIP session
        assert!(matches!(
            media
                .proxy_session_patch(
                    &whip_proxy_id,
                    2,
                    None,
                    Bytes::from_static(b"a=candidate:1"),
                    "application/trickle-ice-sdpfrag",
                    None,
                )
                .await,
            Err(MediaError::Forbidden(_))
        ));
        assert!(matches!(
            media.proxy_session_delete(&whip_proxy_id, 2, None).await,
            Err(MediaError::Forbidden(_))
        ));
        assert!(media.lookup_proxy_session(&whip_proxy_id).is_some());

        // OBS token cannot PATCH viewer's WHEP session; viewer can PATCH with If-Match
        assert!(matches!(
            media
                .proxy_session_patch(
                    &whep_proxy_id,
                    2,
                    Some(ver),
                    Bytes::from_static(b"cand"),
                    "application/trickle-ice-sdpfrag",
                    None,
                )
                .await,
            Err(MediaError::Forbidden(_))
        ));
        let patch_resp = media
            .proxy_session_patch(
                &whep_proxy_id,
                2,
                None,
                Bytes::from_static(b"a=candidate:1"),
                "application/trickle-ice-sdpfrag",
                Some("\"whep-2\""),
            )
            .await
            .unwrap();
        assert_eq!(patch_resp.status, reqwest::StatusCode::NO_CONTENT);
        assert_eq!(
            mock.patch_calls.lock().unwrap()[0].2.as_deref(),
            Some("\"whep-2\"")
        );

        // Stale OBS token version cannot PATCH OBS WHIP session
        room.bump_obs_token_version();
        assert!(matches!(
            media
                .proxy_session_patch(
                    &whip_proxy_id,
                    1,
                    Some(ver),
                    Bytes::from_static(b"cand"),
                    "application/trickle-ice-sdpfrag",
                    None,
                )
                .await,
            Err(MediaError::Unauthorized(_))
        ));

        // Re-publishing OBS with the new token version replaces the old session and can be deleted cleanly
        let cur_ver = room.obs_token_version();
        let new_whip_resp = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(cur_ver),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        let new_whip_proxy_id = new_whip_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .unwrap()
            .1
            .trim_start_matches("/rtc/session/")
            .to_string();
        let new_whep_resp = media
            .proxy_whep(&link, 2, None, Bytes::from_static(b"v=0"), "application/sdp")
            .await
            .unwrap();
        let new_whep_proxy_id = new_whep_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .unwrap()
            .1
            .trim_start_matches("/rtc/session/")
            .to_string();

        let _ = drain_events(&mut rx2);
        let del_resp = media
            .proxy_session_delete(&new_whip_proxy_id, 1, Some(cur_ver))
            .await
            .unwrap();
        assert_eq!(del_resp.status, reqwest::StatusCode::OK);
        assert!(!room.has_active_streams());
        assert!(media.lookup_proxy_session(&new_whip_proxy_id).is_none());
        assert!(media.lookup_proxy_session(&new_whep_proxy_id).is_none());
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamEnded(se) if se.reason == "publisher_closed"
        )));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_update_preference_and_teardown_force_stop() {
        let mock = MockLiveion::with_secret(None);
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;
        let cfg = test_config(base_url, None);
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(1),
            Duration::from_millis(120),
            Duration::from_secs(3),
        );

        let room = rooms.create_host_by(1, "PrefRoom".into()).await;
        let link = room.share_link();
        let (tx1, mut rx1) = mpsc::channel(64);
        let (tx2, mut rx2) = mpsc::channel(64);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        let _ = drain_events(&mut rx1);
        let _ = drain_events(&mut rx2);

        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 3 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);
        let _ = drain_events(&mut rx1);
        let _ = drain_events(&mut rx2);

        // Host switches preference to ForceSfu -> unicasts RtcPrepareSfu("host_preference")
        let ret = media
            .update_preference(&link, 1, &sid, TransportPreference::ForceSfu)
            .await
            .unwrap();
        assert_eq!(ret, TransportMode::P2p);
        assert!(drain_events(&mut rx1).iter().any(|e| matches!(
            e,
            ChatEvent::RtcPrepareSfu(p) if p.stream_id == sid && p.reason == "host_preference"
        )));

        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamModeChanged(m) if m.stream_id == sid && m.transport_mode == TransportMode::Sfu && m.reason == "host_preference"
        )));

        // Host switches back to P2pOnly -> immediate transition to P2p
        let ret2 = media
            .update_preference(&link, 1, &sid, TransportPreference::P2pOnly)
            .await
            .unwrap();
        assert_eq!(ret2, TransportMode::P2p);
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamModeChanged(m) if m.stream_id == sid && m.transport_mode == TransportMode::P2p && m.reason == "host_preference"
        )));

        // Starting a new browser stream replaces old one and sends RtcForceStop("replaced")
        let _ = drain_events(&mut rx1);
        let (_sid2, _) = media
            .start_browser_stream(&link, 1, TransportPreference::P2pOnly)
            .await
            .unwrap();
        assert!(drain_events(&mut rx1).iter().any(|e| matches!(
            e,
            ChatEvent::RtcForceStop(fs) if fs.stream_id == sid && fs.reason == "replaced"
        )));

        // Host transfer teardown sends RtcForceStop("host_transferred")
        let removed = rooms.change_host(&link, 2).await.unwrap().unwrap();
        media
            .teardown_session(&link, removed, "host_transferred")
            .await;
        assert!(drain_events(&mut rx1).iter().any(|e| matches!(
            e,
            ChatEvent::RtcForceStop(fs) if fs.reason == "host_transferred"
        )));

        // OBS stream rejects update_preference with BadRequest
        media
            .proxy_whip(
                &link,
                2,
                StreamSource::Obs,
                Some(room.obs_token_version()),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        let obs_sid = StreamSession::stream_id_for(&link, 2, StreamSource::Obs);
        assert!(matches!(
            media
                .update_preference(&link, 2, &obs_sid, TransportPreference::P2pOnly)
                .await,
            Err(MediaError::BadRequest(_))
        ));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_sse_snapshot_parsing_and_spawn_sse_sync() {
        // 1. Snapshot JSON format matrix
        let arr = sse::parse_sse_stream_ids(
            r#"[{"id":"s1","publish":{}},{"id":"s2","publish":null},{"id":"s3","publish":false}]"#,
        )
        .unwrap();
        assert_eq!(arr, HashSet::from(["s1".to_string()]));

        let map = sse::parse_sse_stream_ids(
            r#"{"s1":{"publish":{"id":"p1"}},"s2":{"publish":null}}"#,
        )
        .unwrap();
        assert_eq!(map, HashSet::from(["s1".to_string()]));

        let wrapped = sse::parse_sse_stream_ids(r#"{"streams":[{"id":"s9"}]}"#).unwrap();
        assert_eq!(wrapped, HashSet::from(["s9".to_string()]));

        assert_eq!(sse::parse_sse_stream_ids("[]").unwrap(), HashSet::new());
        assert_eq!(sse::parse_sse_stream_ids("{}").unwrap(), HashSet::new());
        assert!(sse::parse_sse_stream_ids(r#"{"error":"unauthorized"}"#).is_none());
        assert!(sse::parse_sse_stream_ids(r#"{"status":"ok"}"#).is_none());
        assert!(sse::parse_sse_stream_ids("keepalive").is_none());

        // 2. Live SSE sync task against mock liveion SSE endpoint
        let mock = MockLiveion::with_secret(Some("sse-sec"));
        mock.sse_frames
            .lock()
            .unwrap()
            .push(": heartbeat\n\ndata: [{\"id\":\"other__1__obs\",\"publish\":{}}]\n\n".to_string());
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;
        let cfg = test_config(base_url, Some("sse-sec"));
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(10),
            Duration::from_secs(15),
            Duration::from_millis(80),
        );

        let room = rooms.create_host_by(1, "SseLive".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, mut rx2) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(room.obs_token_version()),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        let obs_sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        let _ = drain_events(&mut rx2);

        // Let the OBS stream pass the 80ms SSE grace period before spawning SSE sync
        tokio::time::sleep(Duration::from_millis(110)).await;
        let sse_handle = media.spawn_sse_sync();
        tokio::time::sleep(Duration::from_millis(120)).await;

        assert!(!room.has_active_streams());
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamEnded(se) if se.stream_id == obs_sid && se.reason == "source_disconnected"
        )));

        sse_handle.abort();
        server_handle.abort();
    }

    #[tokio::test]
    async fn test_upstream_status_error_and_p2p_to_sfu_cutover_grace_period() {
        let mock = MockLiveion::with_secret(Some("real-secret"));
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;

        // Wrong secret triggers UpstreamStatus(401)
        let bad_cfg = test_config(base_url.clone(), Some("wrong-secret"));
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let bad_media = MediaService::new(bad_cfg, rooms.clone());
        let room_err = rooms.create_host_by(1, "ErrAuth".into()).await;
        let err = bad_media
            .proxy_whip(
                &room_err.share_link(),
                1,
                StreamSource::Obs,
                Some(room_err.obs_token_version()),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            MediaError::UpstreamStatus(reqwest::StatusCode::UNAUTHORIZED, _)
        ));

        // Aged P2P stream upgraded to SFU still receives full `sse_grace` window
        let cfg = test_config(base_url, Some("real-secret"));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(1),
            Duration::from_secs(15),
            Duration::from_millis(150),
        );
        let room = rooms.create_host_by(1, "CutoverGrace".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(32);
        let (tx2, _rx2) = mpsc::channel(32);
        let (tx3, _rx3) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let (sid, _) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 1 })
            .await
            .unwrap();
        // Wait longer than sse_grace (150ms) while still in P2P
        tokio::time::sleep(Duration::from_millis(200)).await;

        rooms.join_room(&link, 3, tx3).await.unwrap();
        media.on_viewer_joined(&link, 3).await;
        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();

        // Immediately after cutover, SFU stream must survive empty SSE snapshot
        media.reconcile_sse_snapshot(&HashSet::new()).await;
        assert!(room.has_active_streams());
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::Sfu
        );

        // Once 150ms grace elapses after SFU cutover, empty SSE snapshot cleans it up
        tokio::time::sleep(Duration::from_millis(200)).await;
        media.reconcile_sse_snapshot(&HashSet::new()).await;
        assert!(!room.has_active_streams());

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_hysteresis_not_scheduled_before_whip_ingest_exists() {
        let mock = MockLiveion::with_secret(None);
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;
        let cfg = test_config(base_url, None);
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(1),
            Duration::from_millis(120),
            Duration::from_secs(3),
        );

        let room = rooms.create_host_by(1, "PreWhipHysteresis".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(64);
        let (tx2, mut rx2) = mpsc::channel(64);
        let (tx3, _rx3) = mpsc::channel(64);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        rooms.join_room(&link, 3, tx3).await.unwrap();
        let _ = drain_events(&mut rx2);

        // 1. Pre-declare in SFU mode (2 viewers > p2p_max_viewers=1), liveion_resource == None
        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 1 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::Sfu);
        assert!(room.streams().get(&sid).unwrap().liveion_resource.is_none());
        assert!(drain_events(&mut rx2).is_empty());

        // 2. Viewer 3 leaves BEFORE proxy_whip creates liveion ingest -> must NOT flip to P2p
        rooms.leave_room(&link, 3).await.unwrap();
        media.on_viewer_left(&link, 3).await;
        let _ = drain_events(&mut rx2);

        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::Sfu
        );
        assert!(drain_events(&mut rx2).is_empty());

        // 3. proxy_whip arrives -> emits StreamStarted(Sfu), NOT StreamModeChanged
        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        let start_evs = drain_events(&mut rx2);
        assert!(start_evs.iter().any(|e| matches!(
            e,
            ChatEvent::StreamStarted(s) if s.stream_id == sid && s.transport_mode == TransportMode::Sfu
        )));
        assert!(!start_evs
            .iter()
            .any(|e| matches!(e, ChatEvent::StreamModeChanged(_))));

        // 4. Since viewer_count (1) <= 1 and ingest now exists, post-WHIP hysteresis recovers to P2p
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::P2p
        );
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamModeChanged(m) if m.stream_id == sid && m.transport_mode == TransportMode::P2p && m.reason == "viewer_recovered"
        )));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_mid_cutover_viewer_departure_schedules_hysteresis_once_whip_completes() {
        let whip_entered = Arc::new(Notify::new());
        let whip_release = Arc::new(Notify::new());
        let mut mock = MockLiveion::with_secret(None);
        mock.whip_entered = Some(whip_entered.clone());
        mock.whip_release = Some(whip_release.clone());
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;
        let cfg = test_config(base_url, None);
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::with_timings(
            cfg,
            rooms.clone(),
            Duration::from_secs(2),
            Duration::from_millis(120),
            Duration::from_secs(3),
        );

        let room = rooms.create_host_by(1, "MidCutoverLeave".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(64);
        let (tx2, mut rx2) = mpsc::channel(64);
        let (tx3, _rx3) = mpsc::channel(64);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 1 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);

        rooms.join_room(&link, 3, tx3).await.unwrap();
        media.on_viewer_joined(&link, 3).await;
        assert!(room.streams().get(&sid).unwrap().switching_to_sfu);
        let _ = drain_events(&mut rx2);

        // Start proxy_whip in background; wait until mock liveion receives it while still in P2p
        let media_bg = media.clone();
        let link_bg = link.clone();
        let whip_task = tokio::spawn(async move {
            media_bg
                .proxy_whip(
                    &link_bg,
                    1,
                    StreamSource::Browser,
                    None,
                    Bytes::from_static(b"v=0"),
                    "application/sdp",
                )
                .await
        });
        whip_entered.notified().await;

        // Viewer 3 leaves while WHIP cutover POST is in flight (`transport_mode == P2p`)
        rooms.leave_room(&link, 3).await.unwrap();
        media.on_viewer_left(&link, 3).await;

        // Unblock mock WHIP -> completes transition to Sfu, then auto-schedules hysteresis
        whip_release.notify_one();
        whip_task.await.unwrap().unwrap();

        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::Sfu
        );
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamModeChanged(m) if m.stream_id == sid && m.transport_mode == TransportMode::Sfu
        )));

        // Without any further viewer join/leave, hysteresis fires and recovers to P2p
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(
            room.streams().get(&sid).unwrap().transport_mode,
            TransportMode::P2p
        );
        assert!(drain_events(&mut rx2).iter().any(|e| matches!(
            e,
            ChatEvent::StreamModeChanged(m) if m.stream_id == sid && m.transport_mode == TransportMode::P2p && m.reason == "viewer_recovered"
        )));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_failed_obs_proxy_whip_after_replacing_stream_runs_post_stream_ended_check() {
        let mock = MockLiveion::with_secret(Some("obs-sec"));
        let (base_url, server_handle) = spawn_mock_liveion(mock.clone()).await;
        let cfg = test_config(base_url, Some("obs-sec"));
        let rooms = Rooms::with_release_duration(Duration::from_millis(100));
        let media = MediaService::new(cfg, rooms.clone());

        // Case A: Host offline with viewer watching when replacement OBS WHIP fails -> deferred host transfer
        let room = rooms.create_host_by(1, "ObsReplaceFail".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let ver = room.obs_token_version();
        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(ver),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        let obs_sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);

        rooms.leave_room(&link, 1).await.unwrap();
        assert_eq!(room.host_id(), 1);
        let _ = drain_events(&mut rx2);

        mock.fail_next_whip.store(true, Ordering::SeqCst);
        let err = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(ver),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            MediaError::UpstreamStatus(reqwest::StatusCode::INTERNAL_SERVER_ERROR, _)
        ));
        assert!(!room.has_active_streams());
        assert_eq!(room.host_id(), 2);
        assert!(room.obs_token_version() > ver);

        let evs2 = drain_events(&mut rx2);
        assert!(evs2.iter().any(|e| matches!(
            e,
            ChatEvent::StreamEnded(se) if se.stream_id == obs_sid && se.reason == "replaced"
        )));
        assert!(evs2.iter().any(|e| matches!(
            e,
            ChatEvent::Transfer(t) if t.host_id == 2
        )));

        // Case B: Empty room when replacement OBS WHIP fails -> schedules room release
        let solo_room = rooms.create_host_by(10, "SoloObsReplaceFail".into()).await;
        let solo_link = solo_room.share_link();
        let (tx10, _rx10) = mpsc::channel(16);
        rooms.join_room(&solo_link, 10, tx10).await.unwrap();
        let solo_ver = solo_room.obs_token_version();
        media
            .proxy_whip(
                &solo_link,
                10,
                StreamSource::Obs,
                Some(solo_ver),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        rooms.leave_room(&solo_link, 10).await.unwrap();

        mock.fail_next_whip.store(true, Ordering::SeqCst);
        let err_solo = media
            .proxy_whip(
                &solo_link,
                10,
                StreamSource::Obs,
                Some(solo_ver),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err_solo,
            MediaError::UpstreamStatus(reqwest::StatusCode::INTERNAL_SERVER_ERROR, _)
        ));

        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(rooms.get_room_by_link(&solo_link).is_err());

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_failed_initial_sfu_whip_removes_ghost_session_and_preserves_p2p_cutover() {
        let mock = MockLiveion::with_secret(None);
        let (base_url, server_handle) = spawn_mock_liveion(mock.clone()).await;
        let cfg = test_config(base_url, None);
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));
        let media = MediaService::new(cfg, rooms.clone());

        // Case A: Initial SFU pre-declaration followed by failing WHIP removes ghost session
        let room = rooms.create_host_by(1, "StillbornSfu".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, mut rx2) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        let _ = drain_events(&mut rx2);

        let (sfu_sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::ForceSfu)
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::Sfu);
        assert!(room.has_active_streams());

        mock.fail_next_whip.store(true, Ordering::SeqCst);
        let err = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            MediaError::UpstreamStatus(reqwest::StatusCode::INTERNAL_SERVER_ERROR, _)
        ));
        assert!(
            !room.has_active_streams(),
            "failed initial SFU proxy_whip must remove stillborn ghost session {sfu_sid}"
        );
        assert!(drain_events(&mut rx2).is_empty());

        // Case B: P2P -> SFU cutover WHIP failure must preserve existing P2P session
        let (p2p_sid, p2p_mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 3 })
            .await
            .unwrap();
        assert_eq!(p2p_mode, TransportMode::P2p);
        let _ = drain_events(&mut rx2);

        media
            .update_preference(&link, 1, &p2p_sid, TransportPreference::ForceSfu)
            .await
            .unwrap();
        mock.fail_next_whip.store(true, Ordering::SeqCst);
        let cutover_err = media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap_err();
        assert!(matches!(
            cutover_err,
            MediaError::UpstreamStatus(reqwest::StatusCode::INTERNAL_SERVER_ERROR, _)
        ));
        let preserved = room.streams().get(&p2p_sid).expect("P2P session must remain active");
        assert_eq!(preserved.transport_mode, TransportMode::P2p);

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_start_browser_stream_revalidates_host_after_teardown_await() {
        let delete_entered = Arc::new(Notify::new());
        let delete_release = Arc::new(Notify::new());
        let mut mock = MockLiveion::with_secret(None);
        mock.delete_entered = Some(delete_entered.clone());
        mock.delete_release = Some(delete_release.clone());
        let (base_url, server_handle) = spawn_mock_liveion(mock).await;
        let cfg = test_config(base_url, None);
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::new(cfg, rooms.clone());

        let room = rooms.create_host_by(1, "StartRevalidate".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, _rx2) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Obs,
                Some(room.obs_token_version()),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();

        let media_bg = media.clone();
        let link_bg = link.clone();
        let start_task = tokio::spawn(async move {
            media_bg
                .start_browser_stream(&link_bg, 1, TransportPreference::P2pOnly)
                .await
        });

        delete_entered.notified().await;
        rooms.change_host(&link, 2).await.unwrap();
        delete_release.notify_one();

        let err = start_task.await.unwrap().unwrap_err();
        assert!(matches!(err, MediaError::Forbidden(_)));
        assert!(!room.has_active_streams());

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_proxy_whep_cleans_up_upstream_when_stream_recovers_to_p2p_in_flight() {
        let whep_entered = Arc::new(Notify::new());
        let whep_release = Arc::new(Notify::new());
        let mut mock = MockLiveion::with_secret(None);
        mock.whep_entered = Some(whep_entered.clone());
        mock.whep_release = Some(whep_release.clone());
        let (base_url, server_handle) = spawn_mock_liveion(mock.clone()).await;
        let cfg = test_config(base_url, None);
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::new(cfg, rooms.clone());

        let room = rooms.create_host_by(1, "WhepRace".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, _rx2) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let (sid, _) = media
            .start_browser_stream(&link, 1, TransportPreference::ForceSfu)
            .await
            .unwrap();
        media
            .proxy_whip(
                &link,
                1,
                StreamSource::Browser,
                None,
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();

        let media_bg = media.clone();
        let link_bg = link.clone();
        let sid_bg = sid.clone();
        let whep_task = tokio::spawn(async move {
            media_bg
                .proxy_whep(&link_bg, 2, Some(&sid_bg), Bytes::from_static(b"v=0"), "application/sdp")
                .await
        });

        whep_entered.notified().await;
        // Host switches back to P2pOnly while WHEP POST is in flight; stream_id still exists, but mode is now P2p.
        media
            .update_preference(&link, 1, &sid, TransportPreference::P2pOnly)
            .await
            .unwrap();
        whep_release.notify_one();

        let err = whep_task.await.unwrap().unwrap_err();
        assert!(matches!(err, MediaError::NotFound(_)));
        assert_eq!(mock.delete_calls.lock().unwrap().len(), 1);
        assert!(media.proxy_sessions.iter().all(|e| e.value().role != ProxyRole::Whep));

        server_handle.abort();
    }

    #[tokio::test]
    async fn test_sse_event_filtering_and_inactive_publish_shapes() {
        // Verify numeric 0 and empty array publish fields are inactive, while 1 and non-empty array are active.
        let parsed = sse::parse_sse_stream_ids(
            r#"[{"id":"s_zero","publish":0},{"id":"s_empty_arr","publish":[]},{"id":"s_one","publish":1},{"id":"s_arr","publish":[{"id":"p1"}]}]"#,
        )
        .unwrap();
        assert_eq!(
            parsed,
            HashSet::from(["s_one".to_string(), "s_arr".to_string()])
        );

        let room = {
            let mock = MockLiveion::with_secret(None);
            let rooms = Rooms::with_release_duration(Duration::from_secs(5));
            let room = rooms.create_host_by(1, "SseFilter".into()).await;
            let link = room.share_link();
            let (tx1, _rx1) = mpsc::channel(16);
            rooms.join_room(&link, 1, tx1).await.unwrap();

            let obs_sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
            // Non-snapshot SSE events (`ping`, `heartbeat`, `error`) with empty data must NOT drop active streams,
            // and `event:` must reset on blank line so a subsequent unnamed snapshot is processed.
            *mock.sse_frames.lock().unwrap() = vec![
                "event: ping\ndata: []\n\n".to_string(),
                "event: heartbeat\ndata: {}\n\n".to_string(),
                "event: error\ndata: {\"streams\":[]}\n\n".to_string(),
                "event: ping\n\n".to_string(),
                format!("data: [{{\"id\":\"{obs_sid}\",\"publish\":1}}]\n\n"),
            ];

            let (base_url, server_handle) = spawn_mock_liveion(mock).await;
            let cfg = test_config(base_url, None);
            let media = MediaService::with_timings(
                cfg,
                rooms.clone(),
                Duration::from_secs(10),
                Duration::from_secs(15),
                Duration::from_millis(50),
            );

            media
                .proxy_whip(
                    &link,
                    1,
                    StreamSource::Obs,
                    Some(room.obs_token_version()),
                    Bytes::from_static(b"v=0"),
                    "application/sdp",
                )
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(80)).await;

            let sse_handle = media.spawn_sse_sync();
            tokio::time::sleep(Duration::from_millis(120)).await;
            assert!(room.has_active_streams());

            // Now send an explicit `event: streams` frame with publish: [] -> marks stream inactive and cleans it up.
            sse_handle.abort();
            server_handle.abort();
            (room, obs_sid)
        };

        let mock2 = MockLiveion::with_secret(None);
        mock2.sse_frames.lock().unwrap().push(format!(
            "event: streams\ndata: [{{\"id\":\"{}\",\"publish\":[]}}]\n\n",
            room.1
        ));
        let (base_url2, server_handle2) = spawn_mock_liveion(mock2).await;
        let cfg2 = test_config(base_url2, None);
        let rooms2 = Rooms::with_release_duration(Duration::from_secs(5));
        let room2 = rooms2.create_host_by(1, "SseStreamsEvt".into()).await;
        let link2 = room2.share_link();
        let (tx2, _rx2) = mpsc::channel(16);
        rooms2.join_room(&link2, 1, tx2).await.unwrap();
        let media2 = MediaService::with_timings(
            cfg2,
            rooms2,
            Duration::from_secs(10),
            Duration::from_secs(15),
            Duration::from_millis(50),
        );
        media2
            .proxy_whip(
                &link2,
                1,
                StreamSource::Obs,
                Some(room2.obs_token_version()),
                Bytes::from_static(b"v=0"),
                "application/sdp",
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        let sse_handle2 = media2.spawn_sse_sync();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!room2.has_active_streams());

        sse_handle2.abort();
        server_handle2.abort();
    }

    #[test]
    fn test_parse_sse_live777_v0102_publish_object_shape() {
        let payload = r#"[
            {
                "id": "roomA__1__obs",
                "createdAt": 1700000000,
                "publish": {
                    "leaveAt": 0,
                    "sessions": [
                        { "id": "pub-1", "createdAt": 1700000001, "leaveAt": 0, "state": "connected", "hasDataChannel": false }
                    ]
                },
                "subscribe": { "leaveAt": 0, "sessions": [] },
                "codecs": []
            },
            {
                "id": "roomB__2__obs",
                "createdAt": 1700000000,
                "publish": {
                    "leaveAt": 1700000010,
                    "sessions": []
                },
                "subscribe": { "leaveAt": 0, "sessions": [] },
                "codecs": []
            },
            {
                "id": "roomC__3__obs",
                "createdAt": 1700000000,
                "publish": {
                    "leaveAt": 1700000020,
                    "sessions": [
                        { "id": "pub-3", "createdAt": 1700000001, "leaveAt": 1700000020, "state": "closed", "hasDataChannel": false }
                    ]
                },
                "subscribe": { "leaveAt": 0, "sessions": [] },
                "codecs": []
            }
        ]"#;

        let ids = sse::parse_sse_stream_ids(payload).expect("valid live777 v0.10.2 SSE array");
        assert!(ids.contains("roomA__1__obs"), "active connected session should be kept");
        assert!(
            !ids.contains("roomB__2__obs"),
            "live777 v0.10.2 stream with publish.sessions=[] must be treated as inactive"
        );
        assert!(
            !ids.contains("roomC__3__obs"),
            "live777 v0.10.2 stream whose publish sessions are all closed/failed must be treated as inactive"
        );
    }
}
