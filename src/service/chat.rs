use thiserror::Error as ThisError;

use std::sync::Arc;
use axum::extract::ws::{Message, WebSocket};
use futures::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use crate::controller::Response;
use super::{room, user, Repository};
use crate::model::chat::{
    ClientRtcSignal, Event as ChatEvent, Payload as ChatPayload, Signal as ChatSignal, gen_id,
};
use crate::service::media::{MediaService, StreamSession, StreamSource, TransportMode};
use crate::service::room::{Room, Rooms};

const MPSC_BUF_SIZE: usize = 256;

#[derive(ThisError, Debug)]
pub enum ChatError {
    #[error("{0}")]
    UserError(#[from] user::UserError),

    #[error("{0}")]
    RoomError(#[from] room::RoomError),
    
    #[error("Socket error")]
    SocketError(#[from] axum::Error),
    
    #[error("Internal error")]
    InternalError,
    
    #[error("Service error")]
    ServiceError(#[from] super::Error),
}

impl From<ChatError> for Response {
    fn from(e: ChatError) -> Self {
        Response::error(&e.to_string())
    }
}

impl From<&ChatSignal> for Message {
    fn from(value: &ChatSignal) -> Self {
        Message::Text(serde_json::to_string(value).unwrap().into())
    }
}

/// Upgrade a room WebSocket connection, dispatch signaling frames, and coordinate media lifecycle.
pub async fn handle_websocket(
    socket: WebSocket,
    room_link: String,
    user_id: i32,
    repo: Arc<dyn Repository>,
    rooms: Rooms,
    media: MediaService,
) -> Result<(), ChatError> {
    let _user = user::get_user_by_id(repo, user_id).await?;
    let (tx, mut rx) = mpsc::channel::<Arc<ChatSignal>>(MPSC_BUF_SIZE);
    let (mut sender, mut recver) = socket.split();

    rooms.join_room(&room_link, user_id, tx.clone()).await?;
    media.on_viewer_joined(&room_link, user_id).await;

    let recv_rooms = rooms.clone();
    let recv_media = media.clone();
    let recv_link = room_link.clone();
    let _tx = tx.clone();
    let recv_fut = async move {
        while let Some(Ok(msg)) = recver.next().await {
            match msg {
                Message::Text(text) => {
                    if let Ok(signal) = serde_json::from_str::<ChatSignal>(&text) {
                        if let Some(reply) =
                            handle_client_signal(&recv_rooms, &recv_media, &recv_link, user_id, &signal)
                                .await
                        {
                            if let Err(e) = _tx.send(Arc::new(reply)).await {
                                eprintln!("send error: {:?}", e);
                            }
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok(())
    };

    let send_fut = async move {
        while let Some(msg) = rx.recv().await {
            sender.send(msg.as_ref().into()).await.map_err(ChatError::from)?;
        }
        Ok(())
    };

    let mut recv_task: JoinHandle<Result<(), ChatError>> = tokio::spawn(recv_fut);
    let mut send_task: JoinHandle<Result<(), ChatError>> = tokio::spawn(send_fut);

    tokio::select! {
        _ = &mut recv_task => {
            send_task.abort();
            let _ = send_task.await;
        }
        _ = &mut send_task => {
            recv_task.abort();
            let _ = recv_task.await;
        }
    }

    drop(tx);
    handle_user_disconnect(&rooms, &media, &room_link, user_id).await;

    Ok(())
}

/// Route an authenticated client signaling frame (`Ping` or `RtcClient`) within a room.
pub async fn handle_client_signal(
    rooms: &Rooms,
    media: &MediaService,
    room_link: &str,
    authed_user_id: i32,
    signal: &ChatSignal,
) -> Option<ChatSignal> {
    match signal.payload() {
        ChatPayload::Ping(_) => ping_pong(signal),
        ChatPayload::RtcClient(rtc) => {
            handle_rtc_client_signal(rooms, media, room_link, authed_user_id, rtc).await;
            None
        }
        _ => None,
    }
}

async fn handle_rtc_client_signal(
    rooms: &Rooms,
    media: &MediaService,
    room_link: &str,
    authed_user_id: i32,
    rtc: &ClientRtcSignal,
) {
    let Ok(room) = rooms.get_room_by_link(room_link) else {
        return;
    };
    if room.contains_user(authed_user_id).is_err() {
        return;
    }

    let stream_id = match rtc {
        ClientRtcSignal::RtcViewerReady(v) => &v.stream_id,
        ClientRtcSignal::RtcOffer(o) => &o.stream_id,
        ClientRtcSignal::RtcAnswer(a) => &a.stream_id,
        ClientRtcSignal::RtcIce(i) => &i.stream_id,
        ClientRtcSignal::RtcP2pFailed(f) => &f.stream_id,
    };

    let Some(session) = room.streams().get(stream_id).map(|e| e.value().clone()) else {
        return;
    };

    match rtc {
        ClientRtcSignal::RtcViewerReady(v) => {
            if authed_user_id != session.publisher_id
                && session.transport_mode == TransportMode::P2p
            {
                unicast_rtc_event(
                    &room,
                    room_link,
                    session.publisher_id,
                    ChatEvent::rtc_peer_join(v.stream_id.clone(), authed_user_id),
                )
                .await;
            }
        }
        ClientRtcSignal::RtcOffer(o) => {
            relay_peer_rtc(
                &room,
                room_link,
                &session,
                authed_user_id,
                o.target_user_id,
                ChatEvent::rtc_offer(
                    o.stream_id.clone(),
                    authed_user_id,
                    o.target_user_id,
                    o.sdp.clone(),
                ),
            )
            .await;
        }
        ClientRtcSignal::RtcAnswer(a) => {
            relay_peer_rtc(
                &room,
                room_link,
                &session,
                authed_user_id,
                a.target_user_id,
                ChatEvent::rtc_answer(
                    a.stream_id.clone(),
                    authed_user_id,
                    a.target_user_id,
                    a.sdp.clone(),
                ),
            )
            .await;
        }
        ClientRtcSignal::RtcIce(i) => {
            relay_peer_rtc(
                &room,
                room_link,
                &session,
                authed_user_id,
                i.target_user_id,
                ChatEvent::rtc_ice(
                    i.stream_id.clone(),
                    authed_user_id,
                    i.target_user_id,
                    i.candidate.clone(),
                ),
            )
            .await;
        }
        ClientRtcSignal::RtcP2pFailed(f) => {
            media
                .on_p2p_failed(room_link, &f.stream_id, authed_user_id, &f.reason)
                .await;
        }
    }
}

async fn relay_peer_rtc(
    room: &Room,
    room_link: &str,
    session: &StreamSession,
    authed_user_id: i32,
    target_user_id: i32,
    event: ChatEvent,
) {
    if session.source != StreamSource::Browser
        || target_user_id == authed_user_id
        || room.contains_user(target_user_id).is_err()
        || (authed_user_id != session.publisher_id && target_user_id != session.publisher_id)
    {
        return;
    }
    unicast_rtc_event(room, room_link, target_user_id, event).await;
}

async fn unicast_rtc_event(room: &Room, room_link: &str, target_user_id: i32, event: ChatEvent) {
    let signal = ChatSignal::event(gen_id(), -1, event);
    if let Err(e) = room.send_to_user(target_user_id, signal).await {
        eprintln!(
            "rtc unicast loss to user {} in room {}: {}",
            target_user_id, room_link, e
        );
    }
}

/// Remove the disconnecting user from the room and clean up any removed browser stream without double-emitting `stream_ended`.
pub(crate) async fn handle_user_disconnect(
    rooms: &Rooms,
    media: &MediaService,
    room_link: &str,
    user_id: i32,
) {
    match rooms.leave_room(room_link, user_id).await {
        Ok(Some(browser_stream)) => {
            media
                .cleanup_session_resources(room_link, &browser_stream)
                .await;
        }
        Ok(None) => {
            media.on_viewer_left(room_link, user_id).await;
        }
        Err(e) => {
            eprintln!(
                "leave_room error for user {} in room {}: {}",
                user_id, room_link, e
            );
        }
    }
}

// use super::room::{Room};

// pub async fn create_room(repo: Arc<dyn Repository>, user_id: i32) -> Result<Room, ChatError> {
//     let user = user::get_user_by_id(repo, user_id).await?;
//     Ok(room::create_host_by(user.id))
// }

pub async fn send_message(
    repo: Arc<dyn Repository>, rooms: &Rooms,
    user_id: i32, room_link: String, content: String
) -> Result<(), ChatError> {
    let user = user::get_user_by_id(repo, user_id).await?;
    rooms.send_message(user.id, room_link, content).await?;
    Ok(())
}

fn ping_pong(signal: &ChatSignal) -> Option<ChatSignal> {
    match signal.payload() {
        ChatPayload::Ping(ping) => Some(ChatPayload::pong(ping)),
        _ => None,
    }.map(|payload| ChatSignal::sys(1919810, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use axum::body::Bytes;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::{delete, post};
    use axum::Router;
    use tokio::net::TcpListener;

    use crate::config::AppConfig;
    use crate::model::chat::{
        Author, Event as ChatEvent, Payload as ChatPayload, Signal as ChatSignal,
    };
    use crate::service::media::{MediaService, StreamSource, TransportMode, TransportPreference};
    use crate::service::room::Rooms;

    #[derive(Clone, Default)]
    struct MockLiveion {
        seq: Arc<AtomicUsize>,
        delete_calls: Arc<Mutex<Vec<String>>>,
    }

    async fn mock_whip(
        State(mock): State<MockLiveion>,
        Path(_stream_id): Path<String>,
    ) -> impl IntoResponse {
        let id = mock.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::LOCATION,
            HeaderValue::from_str(&format!("/session/whip-{id}")).unwrap(),
        );
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/sdp"));
        headers.insert(header::ETAG, HeaderValue::from_static("\"w1\""));
        (
            StatusCode::CREATED,
            headers,
            Bytes::from_static(b"v=0\r\ns=whip\r\n"),
        )
    }

    async fn mock_whep(
        State(mock): State<MockLiveion>,
        Path(_stream_id): Path<String>,
    ) -> impl IntoResponse {
        let id = mock.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::LOCATION,
            HeaderValue::from_str(&format!("/session/whep-{id}")).unwrap(),
        );
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/sdp"));
        headers.insert(header::ETAG, HeaderValue::from_static("\"p1\""));
        (
            StatusCode::CREATED,
            headers,
            Bytes::from_static(b"v=0\r\ns=whep\r\n"),
        )
    }

    async fn mock_delete_session(
        State(mock): State<MockLiveion>,
        Path(session_id): Path<String>,
    ) -> impl IntoResponse {
        mock.delete_calls.lock().unwrap().push(session_id);
        StatusCode::OK
    }

    async fn spawn_mock_liveion(mock: MockLiveion) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route("/whip/{stream_id}", post(mock_whip))
            .route("/whep/{stream_id}", post(mock_whep))
            .route("/session/{session_id}", delete(mock_delete_session))
            .with_state(mock);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), handle)
    }

    fn test_config(liveion_url: String) -> Arc<AppConfig> {
        Arc::new(AppConfig {
            bind_addr: "127.0.0.1:0".to_string(),
            jwt_secret: "chat-test-secret".to_string(),
            jwt_exp_mins: 300,
            jwt_long_exp_days: 7,
            db_path: ":memory:".to_string(),
            liveion_internal_url: liveion_url,
            liveion_secret: None,
            public_stun_urls: "stun:stun.cloudflare.com:3478".to_string(),
            room_release_secs: 5,
            max_cover_bytes: 524_288,
            obs_token_exp_hours: 24,
        })
    }

    fn rtc_signal(author: i32, ev: &str, data: serde_json::Value) -> ChatSignal {
        serde_json::from_value(serde_json::json!({
            "id": 1,
            "a": author,
            "t": "5",
            "p": {
                "ev": ev,
                "d": data
            }
        }))
        .expect("valid client rtc signal json")
    }

    fn drain_signals(rx: &mut mpsc::Receiver<Arc<ChatSignal>>) -> Vec<Arc<ChatSignal>> {
        let mut out = Vec::new();
        while let Ok(sig) = rx.try_recv() {
            out.push(sig);
        }
        out
    }

    fn drain_events(rx: &mut mpsc::Receiver<Arc<ChatSignal>>) -> Vec<ChatEvent> {
        drain_signals(rx)
            .into_iter()
            .filter_map(|sig| match sig.payload() {
                ChatPayload::Event(ev) => Some(ev.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_ping_pong() {
        let signal = ChatSignal::new(1919810, 10, ChatPayload::ping(114514, 1919810));
        if let ChatPayload::Pong(pong) = ping_pong(&signal).expect("Invalid signal").payload() {
            assert_eq!(pong.id, 114514);
            assert_eq!(pong.sn, 1919810);
        } else {
            panic!("Invalid pong")
        }
    }

    #[test]
    fn test_mpsc_buf_size_is_256() {
        assert_eq!(MPSC_BUF_SIZE, 256);
    }

    #[tokio::test]
    async fn test_handle_client_signal_ping_returns_pong() {
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::new(test_config("http://127.0.0.1:9".into()), rooms.clone());
        let ping_sig = ChatSignal::new(1, 10, ChatPayload::ping(42, 7));

        let reply = handle_client_signal(&rooms, &media, "missing", 10, &ping_sig)
            .await
            .expect("ping should yield pong reply");
        assert!(matches!(
            reply.payload(),
            ChatPayload::Pong(p) if p.id == 42 && p.sn == 7
        ));
    }

    #[tokio::test]
    async fn test_rtc_offer_overwrites_author_and_unicasts_to_valid_room_member() {
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::new(test_config("http://127.0.0.1:9".into()), rooms.clone());
        let room = rooms.create_host_by(1, "RtcOfferRoom".into()).await;
        let link = room.share_link();

        let (tx1, mut rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        let (tx3, mut rx3) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        rooms.join_room(&link, 3, tx3).await.unwrap();

        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::P2pOnly)
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);
        let _ = drain_signals(&mut rx1);
        let _ = drain_signals(&mut rx2);
        let _ = drain_signals(&mut rx3);

        // 1. Client 1 sends rtc_offer with forged author=999 targeting viewer 2 -> delivered to 2 with from_user_id == 1.
        let forged_offer = rtc_signal(
            999,
            "rtc_offer",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 2,
                "sdp": "v=0\r\noffer",
            }),
        );
        handle_client_signal(&rooms, &media, &link, 1, &forged_offer).await;

        assert!(drain_signals(&mut rx1).is_empty());
        assert!(drain_signals(&mut rx3).is_empty());
        let sigs2 = drain_signals(&mut rx2);
        assert_eq!(sigs2.len(), 1);
        assert!(!matches!(sigs2[0].author(), Author::User(999)));
        assert!(matches!(
            sigs2[0].payload(),
            ChatPayload::Event(ChatEvent::RtcOffer(ev))
                if ev.stream_id == sid && ev.from_user_id == 1 && ev.target_user_id == 2 && ev.sdp == "v=0\r\noffer"
        ));

        // 2. Viewer 2 sends rtc_answer & rtc_ice with forged author=888 targeting host 1 -> delivered to 1 with from_user_id == 2.
        let forged_answer = rtc_signal(
            888,
            "rtc_answer",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 1,
                "sdp": "v=0\r\nanswer",
            }),
        );
        handle_client_signal(&rooms, &media, &link, 2, &forged_answer).await;
        let forged_ice = rtc_signal(
            888,
            "rtc_ice",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 1,
                "candidate": {"candidate": "cand:1", "sdpMid": "0"},
            }),
        );
        handle_client_signal(&rooms, &media, &link, 2, &forged_ice).await;

        assert!(drain_signals(&mut rx2).is_empty());
        assert!(drain_signals(&mut rx3).is_empty());
        let evs1 = drain_events(&mut rx1);
        assert_eq!(evs1.len(), 2);
        assert!(matches!(
            &evs1[0],
            ChatEvent::RtcAnswer(ev) if ev.stream_id == sid && ev.from_user_id == 2 && ev.target_user_id == 1
        ));
        assert!(matches!(
            &evs1[1],
            ChatEvent::RtcIce(ev) if ev.stream_id == sid && ev.from_user_id == 2 && ev.target_user_id == 1
        ));

        // 3. Client 2 sends rtc_offer targeting user 99 (not in room) -> dropped, nothing sent.
        let missing_target = rtc_signal(
            2,
            "rtc_offer",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 99,
                "sdp": "v=0",
            }),
        );
        handle_client_signal(&rooms, &media, &link, 2, &missing_target).await;
        assert!(drain_signals(&mut rx1).is_empty());
        assert!(drain_signals(&mut rx2).is_empty());
        assert!(drain_signals(&mut rx3).is_empty());

        // 4. Viewer 3 sends rtc_offer and rtc_ice targeting viewer 2 (neither is publisher 1) -> dropped.
        let peer_to_peer_offer = rtc_signal(
            3,
            "rtc_offer",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 2,
                "sdp": "v=0",
            }),
        );
        let peer_to_peer_ice = rtc_signal(
            3,
            "rtc_ice",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 2,
                "candidate": {"candidate": "cand:2"},
            }),
        );
        handle_client_signal(&rooms, &media, &link, 3, &peer_to_peer_offer).await;
        handle_client_signal(&rooms, &media, &link, 3, &peer_to_peer_ice).await;

        // 5. Self-targeted offer, non-member sender, and wrong stream_id -> all dropped.
        let self_target = rtc_signal(
            1,
            "rtc_offer",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 1,
                "sdp": "v=0",
            }),
        );
        let non_member_sender = rtc_signal(
            99,
            "rtc_offer",
            serde_json::json!({
                "stream_id": sid,
                "target_user_id": 1,
                "sdp": "v=0",
            }),
        );
        let wrong_stream = rtc_signal(
            1,
            "rtc_offer",
            serde_json::json!({
                "stream_id": "nonexistent",
                "target_user_id": 2,
                "sdp": "v=0",
            }),
        );
        handle_client_signal(&rooms, &media, &link, 1, &self_target).await;
        handle_client_signal(&rooms, &media, &link, 99, &non_member_sender).await;
        handle_client_signal(&rooms, &media, &link, 1, &wrong_stream).await;

        assert!(drain_signals(&mut rx1).is_empty());
        assert!(drain_signals(&mut rx2).is_empty());
        assert!(drain_signals(&mut rx3).is_empty());
    }

    #[tokio::test]
    async fn test_rtc_viewer_ready_sends_peer_join_only_to_p2p_publisher() {
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::new(test_config("http://127.0.0.1:9".into()), rooms.clone());
        let room = rooms.create_host_by(1, "ViewerReadyRoom".into()).await;
        let link = room.share_link();

        let (tx1, mut rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let (sid, _) = media
            .start_browser_stream(&link, 1, TransportPreference::P2pOnly)
            .await
            .unwrap();
        let _ = drain_signals(&mut rx1);
        let _ = drain_signals(&mut rx2);

        // Viewer 2 sends rtc_viewer_ready -> host 1 receives RtcPeerJoin { stream_id, viewer_id: 2 }.
        let viewer_ready = rtc_signal(999, "rtc_viewer_ready", serde_json::json!({ "stream_id": sid }));
        handle_client_signal(&rooms, &media, &link, 2, &viewer_ready).await;
        let evs1 = drain_events(&mut rx1);
        assert_eq!(evs1.len(), 1);
        assert!(matches!(
            &evs1[0],
            ChatEvent::RtcPeerJoin(ev) if ev.stream_id == sid && ev.viewer_id == 2
        ));
        assert!(drain_signals(&mut rx2).is_empty());

        // Host 1 sending rtc_viewer_ready for own stream -> ignored.
        handle_client_signal(&rooms, &media, &link, 1, &viewer_ready).await;
        assert!(drain_signals(&mut rx1).is_empty());
        assert!(drain_signals(&mut rx2).is_empty());

        // Non-member sending rtc_viewer_ready -> ignored.
        handle_client_signal(&rooms, &media, &link, 99, &viewer_ready).await;
        assert!(drain_signals(&mut rx1).is_empty());

        // SFU stream -> rtc_viewer_ready ignored.
        let (sfu_sid, sfu_mode) = media
            .start_browser_stream(&link, 1, TransportPreference::ForceSfu)
            .await
            .unwrap();
        assert_eq!(sfu_mode, TransportMode::Sfu);
        let _ = drain_signals(&mut rx1);
        let _ = drain_signals(&mut rx2);

        let sfu_ready = rtc_signal(2, "rtc_viewer_ready", serde_json::json!({ "stream_id": sfu_sid }));
        handle_client_signal(&rooms, &media, &link, 2, &sfu_ready).await;
        assert!(drain_signals(&mut rx1).is_empty());
        assert!(drain_signals(&mut rx2).is_empty());
    }

    #[tokio::test]
    async fn test_rtc_p2p_failed_triggers_media_service_sfu_cutover() {
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::new(test_config("http://127.0.0.1:9".into()), rooms.clone());
        let room = rooms.create_host_by(1, "P2pFailedRoom".into()).await;
        let link = room.share_link();

        let (tx1, mut rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 3 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);
        let _ = drain_signals(&mut rx1);
        let _ = drain_signals(&mut rx2);

        // Non-member or wrong stream_id is ignored
        let bad_stream = rtc_signal(
            2,
            "rtc_p2p_failed",
            serde_json::json!({ "stream_id": "wrong", "reason": "ice_timeout" }),
        );
        handle_client_signal(&rooms, &media, &link, 2, &bad_stream).await;
        assert!(drain_signals(&mut rx1).is_empty());

        let failed_sig = rtc_signal(
            2,
            "rtc_p2p_failed",
            serde_json::json!({ "stream_id": sid, "reason": "ice_timeout" }),
        );
        handle_client_signal(&rooms, &media, &link, 99, &failed_sig).await;
        assert!(drain_signals(&mut rx1).is_empty());

        // Valid viewer 2 sends rtc_p2p_failed -> host 1 receives RtcPrepareSfu
        handle_client_signal(&rooms, &media, &link, 2, &failed_sig).await;
        let evs1 = drain_events(&mut rx1);
        assert!(evs1.iter().any(|e| matches!(
            e,
            ChatEvent::RtcPrepareSfu(p) if p.stream_id == sid && p.reason == "ice_fallback"
        )));
        assert!(room.streams().get(&sid).unwrap().p2p_failed_viewers.contains(&2));
    }

    #[tokio::test]
    async fn test_disconnect_cleanup_avoids_duplicate_stream_ended_and_cleans_liveion() {
        let mock = MockLiveion::default();
        let (base_url, server_handle) = spawn_mock_liveion(mock.clone()).await;
        let rooms = Rooms::with_release_duration(Duration::from_secs(5));
        let media = MediaService::new(test_config(base_url), rooms.clone());

        let room = rooms.create_host_by(1, "DisconnectRoom".into()).await;
        let link = room.share_link();

        let (tx1, mut rx1) = mpsc::channel(64);
        let (tx2, mut rx2) = mpsc::channel(64);
        let (tx3, mut rx3) = mpsc::channel(64);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let (sid, mode) = media
            .start_browser_stream(&link, 1, TransportPreference::Auto { p2p_max_viewers: 1 })
            .await
            .unwrap();
        assert_eq!(mode, TransportMode::P2p);

        // Viewer 3 joins -> triggers SFU cutover, then WHIP + WHEP establish liveion & proxy sessions
        rooms.join_room(&link, 3, tx3).await.unwrap();
        media.on_viewer_joined(&link, 3).await;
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
        let whip_proxy_id = whip_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .unwrap()
            .1
            .trim_start_matches("/rtc/session/")
            .to_string();
        let whep_resp = media
            .proxy_whep(&link, 2, None, Bytes::from_static(b"v=0\r\n"), "application/sdp")
            .await
            .unwrap();
        let whep_proxy_id = whep_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .unwrap()
            .1
            .trim_start_matches("/rtc/session/")
            .to_string();

        let _ = drain_signals(&mut rx1);
        let _ = drain_signals(&mut rx2);
        let _ = drain_signals(&mut rx3);

        // 1. Browser host 1 disconnects -> StreamEnded("host_left") emitted ONCE, proxies & liveion cleaned up
        handle_user_disconnect(&rooms, &media, &link, 1).await;

        let evs2 = drain_events(&mut rx2);
        let ended2: Vec<_> = evs2
            .iter()
            .filter(|e| matches!(e, ChatEvent::StreamEnded(_)))
            .collect();
        assert_eq!(ended2.len(), 1, "viewers must receive stream_ended exactly once");
        assert!(matches!(
            ended2[0],
            ChatEvent::StreamEnded(se) if se.stream_id == sid && se.reason == "host_left"
        ));
        assert!(evs2.iter().any(|e| matches!(e, ChatEvent::Transfer(_))));

        let evs3 = drain_events(&mut rx3);
        let ended3: Vec<_> = evs3
            .iter()
            .filter(|e| matches!(e, ChatEvent::StreamEnded(_)))
            .collect();
        assert_eq!(ended3.len(), 1);

        assert!(!room.has_active_streams());
        assert!(media.lookup_proxy_session(&whip_proxy_id).is_none());
        assert!(media.lookup_proxy_session(&whep_proxy_id).is_none());
        assert_eq!(
            mock.delete_calls.lock().unwrap().as_slice(),
            &["whip-1".to_string()]
        );

        // 2. New host starts P2P stream, viewer leaves -> publisher receives RtcPeerLeave
        let new_host = room.host_id();
        let viewer = if new_host == 2 { 3 } else { 2 };
        let (p2p_sid, _) = media
            .start_browser_stream(&link, new_host, TransportPreference::P2pOnly)
            .await
            .unwrap();
        let _ = drain_signals(&mut rx2);
        let _ = drain_signals(&mut rx3);

        handle_user_disconnect(&rooms, &media, &link, viewer).await;
        let host_evs = if new_host == 2 {
            drain_events(&mut rx2)
        } else {
            drain_events(&mut rx3)
        };
        assert!(host_evs.iter().any(|e| matches!(
            e,
            ChatEvent::RtcPeerLeave(ev) if ev.stream_id == p2p_sid && ev.viewer_id == viewer
        )));

        // 3. OBS host disconnects -> host_id & OBS stream retained, no StreamEnded
        let (tx4, mut rx4) = mpsc::channel(32);
        rooms.join_room(&link, 4, tx4).await.unwrap();
        media
            .proxy_whip(
                &link,
                new_host,
                StreamSource::Obs,
                Some(room.obs_token_version()),
                Bytes::from_static(b"v=0\r\n"),
                "application/sdp",
            )
            .await
            .unwrap();
        let _ = drain_signals(&mut rx4);

        handle_user_disconnect(&rooms, &media, &link, new_host).await;
        assert_eq!(room.host_id(), new_host);
        assert!(room.has_active_streams());
        let evs4 = drain_events(&mut rx4);
        assert!(!evs4.iter().any(|e| matches!(e, ChatEvent::StreamEnded(_))));
        assert!(!evs4.iter().any(|e| matches!(e, ChatEvent::Transfer(_))));

        server_handle.abort();
    }
}
