use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use dashmap::{DashMap, Entry};
use thiserror::Error;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::model::chat::{Event as ChatEvent, Signal as ChatSignal, gen_id};
use crate::service::room::{Room, RoomError, Rooms};

use super::client::LiveionClient;
use super::types::{StreamSession, StreamSource, TransportMode, TransportPreference};

const DEFAULT_SFU_CUTOVER_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_P2P_HYSTERESIS: Duration = Duration::from_secs(15);
const DEFAULT_SSE_GRACE: Duration = Duration::from_secs(3);

/// Error returned by `MediaService` operations and upstream `liveion` calls.
#[derive(Debug, Error)]
#[allow(dead_code)]
pub enum MediaError {
    #[error("{0}")]
    Room(#[from] RoomError),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Forbidden(String),

    #[error("{0}")]
    Unauthorized(String),

    #[error("{0}")]
    BadRequest(String),

    #[error("Upstream liveion error: {0}")]
    Upstream(String),

    #[error("Upstream liveion returned HTTP {0}: {1}")]
    UpstreamStatus(reqwest::StatusCode, String),
}

/// Direction/role of a proxied RFC 9725 WHIP or WHEP session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ProxyRole {
    Whip,
    Whep,
}

/// Server-side mapping from public `/rtc/session/{proxy_id}` to internal `liveion` session.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct ProxySession {
    pub upstream_location: String,
    pub room_link: String,
    pub stream_id: String,
    pub owner_user_id: i32,
    pub role: ProxyRole,
    pub obs_token_ver: Option<u64>,
}

/// HTTP response returned by `MediaService` proxy methods for Axum forwarding.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct UpstreamResponse {
    pub status: reqwest::StatusCode,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

/// Coordinates Mode A hybrid P2P/SFU stream state, `liveion` HTTP proxying, and SSE reconciliation.
#[derive(Clone)]
pub struct MediaService {
    #[allow(dead_code)]
    pub(crate) config: Arc<AppConfig>,
    pub(crate) rooms: Rooms,
    pub(crate) client: LiveionClient,
    pub(crate) proxy_sessions: Arc<DashMap<String, ProxySession>>,
    pub(crate) hysteresis_tasks: Arc<DashMap<String, (u64, JoinHandle<()>)>>,
    pub(crate) cutover_tasks: Arc<DashMap<String, (u64, JoinHandle<()>)>>,
    pub(crate) cutover_reasons: Arc<DashMap<String, String>>,
    pub(crate) sfu_activated_at: Arc<DashMap<String, DateTime<Utc>>>,
    pub(crate) timer_seq: Arc<AtomicU64>,
    pub(crate) sfu_cutover_timeout: Duration,
    pub(crate) p2p_hysteresis: Duration,
    pub(crate) sse_grace: Duration,
}

#[allow(dead_code)]
impl MediaService {
    /// Create a `MediaService` with production timings (`10s` cutover timeout, `15s` hysteresis, `3s` SSE grace).
    pub fn new(config: Arc<AppConfig>, rooms: Rooms) -> Self {
        Self::with_timings(
            config,
            rooms,
            DEFAULT_SFU_CUTOVER_TIMEOUT,
            DEFAULT_P2P_HYSTERESIS,
            DEFAULT_SSE_GRACE,
        )
    }

    /// Create a `MediaService` with custom timers for deterministic tests.
    pub fn with_timings(
        config: Arc<AppConfig>,
        rooms: Rooms,
        sfu_cutover_timeout: Duration,
        p2p_hysteresis: Duration,
        sse_grace: Duration,
    ) -> Self {
        let client = LiveionClient::new(
            config.liveion_internal_url.clone(),
            config.liveion_secret.clone(),
        );
        Self {
            config,
            rooms,
            client,
            proxy_sessions: Arc::new(DashMap::new()),
            hysteresis_tasks: Arc::new(DashMap::new()),
            cutover_tasks: Arc::new(DashMap::new()),
            cutover_reasons: Arc::new(DashMap::new()),
            sfu_activated_at: Arc::new(DashMap::new()),
            timer_seq: Arc::new(AtomicU64::new(0)),
            sfu_cutover_timeout,
            p2p_hysteresis,
            sse_grace,
        }
    }

    /// Look up a proxy session by ID so HTTP endpoints can resolve `room_link` prior to auth checks.
    pub fn lookup_proxy_session(&self, proxy_id: &str) -> Option<ProxySession> {
        self.proxy_sessions.get(proxy_id).map(|e| e.value().clone())
    }

    /// Declare a browser-published stream and compute its initial Mode A transport mode.
    pub async fn start_browser_stream(
        &self,
        room_link: &str,
        host_id: i32,
        preference: TransportPreference,
    ) -> Result<(String, TransportMode), MediaError> {
        let room = self.rooms.get_room_by_link(room_link)?;
        if room.host_id() != host_id {
            return Err(MediaError::Forbidden(
                "Only the room host can start a stream".into(),
            ));
        }

        // Tear down any existing stream before registering the new broadcast.
        let existing = Self::drain_room_streams(&room);
        let had_existing = !existing.is_empty();
        for old in existing {
            self.teardown_session(room_link, old, "replaced").await;
        }

        // Re-validate after `.await` so a concurrent host transfer cannot allow a deposed host to publish.
        let room = self.rooms.get_room_by_link(room_link)?;
        if room.host_id() != host_id {
            if had_existing {
                self.run_post_ended_check_best_effort(room_link).await;
            }
            return Err(MediaError::Forbidden(
                "Only the room host can start a stream".into(),
            ));
        }

        let viewer_count = Self::count_viewers(&room.users(), host_id);
        let initial_mode = Self::initial_mode_for(preference, viewer_count);
        let stream_id = StreamSession::stream_id_for(room_link, host_id, StreamSource::Browser);
        let session = StreamSession::new_browser(stream_id.clone(), host_id, preference, initial_mode);
        let started_at = session.started_at;

        self.cancel_room_timers(room_link);
        self.sfu_activated_at.remove(&stream_id);
        room.streams().insert(stream_id.clone(), session);
        self.rooms.cancel_release_task(room_link);

        // Defer `stream_started` in initial SFU mode until `proxy_whip` creates upstream ingest.
        if initial_mode == TransportMode::P2p {
            Self::broadcast_event(
                &room,
                ChatEvent::stream_started(
                    stream_id.clone(),
                    host_id,
                    StreamSource::Browser,
                    TransportMode::P2p,
                    started_at,
                ),
            )
            .await;
        }

        Ok((stream_id, initial_mode))
    }

    /// Update transport preference mid-broadcast and trigger cutover or immediate P2P switchback if needed.
    pub async fn update_preference(
        &self,
        room_link: &str,
        host_id: i32,
        stream_id: &str,
        preference: TransportPreference,
    ) -> Result<TransportMode, MediaError> {
        let room = self.rooms.get_room_by_link(room_link)?;
        if room.host_id() != host_id {
            return Err(MediaError::Forbidden(
                "Only the room host can update stream preference".into(),
            ));
        }

        enum PrefAction {
            Keep(TransportMode),
            CancelHysteresis(TransportMode),
            CancelCutover(TransportMode),
            TriggerCutover,
            SwitchToP2pImmediate,
            ScheduleHysteresis,
        }

        let users = room.users();
        let action = {
            let mut session = room
                .streams()
                .get_mut(stream_id)
                .ok_or_else(|| MediaError::NotFound(format!("Stream {stream_id} not found")))?;

            if session.publisher_id != host_id {
                return Err(MediaError::Forbidden(
                    "Only the stream publisher can update preference".into(),
                ));
            }
            if session.source != StreamSource::Browser {
                return Err(MediaError::BadRequest(
                    "Cannot change transport preference on an OBS stream".into(),
                ));
            }

            session.preference = preference;
            let viewer_count = Self::count_viewers(&users, session.publisher_id);
            let has_failed_online = Self::has_failed_viewer_online(&users, &session);

            match session.transport_mode {
                TransportMode::P2p => match preference {
                    TransportPreference::ForceSfu => PrefAction::TriggerCutover,
                    TransportPreference::P2pOnly => {
                        session.switching_to_sfu = false;
                        PrefAction::CancelCutover(TransportMode::P2p)
                    }
                    TransportPreference::Auto { p2p_max_viewers } => {
                        if viewer_count > p2p_max_viewers as usize || has_failed_online {
                            PrefAction::TriggerCutover
                        } else {
                            PrefAction::Keep(TransportMode::P2p)
                        }
                    }
                },
                TransportMode::Sfu => match preference {
                    TransportPreference::ForceSfu => {
                        PrefAction::CancelHysteresis(TransportMode::Sfu)
                    }
                    TransportPreference::P2pOnly => {
                        session.transport_mode = TransportMode::P2p;
                        session.switching_to_sfu = false;
                        PrefAction::SwitchToP2pImmediate
                    }
                    TransportPreference::Auto { .. } => {
                        if Self::is_p2p_recovery_eligible(&users, &session) {
                            PrefAction::ScheduleHysteresis
                        } else {
                            PrefAction::CancelHysteresis(TransportMode::Sfu)
                        }
                    }
                },
            }
        };

        match action {
            PrefAction::Keep(mode) => Ok(mode),
            PrefAction::CancelHysteresis(mode) => {
                self.cancel_timer(&self.hysteresis_tasks, room_link);
                Ok(mode)
            }
            PrefAction::CancelCutover(mode) => {
                self.cancel_timer(&self.cutover_tasks, room_link);
                self.cutover_reasons.remove(room_link);
                Ok(mode)
            }
            PrefAction::TriggerCutover => {
                self.trigger_sfu_cutover(&room, stream_id, "host_preference")
                    .await;
                Ok(TransportMode::P2p)
            }
            PrefAction::SwitchToP2pImmediate => {
                self.cancel_room_timers(room_link);
                self.sfu_activated_at.remove(stream_id);
                Self::broadcast_event(
                    &room,
                    ChatEvent::stream_mode_changed(
                        stream_id.to_string(),
                        TransportMode::P2p,
                        "host_preference".to_string(),
                    ),
                )
                .await;
                Ok(TransportMode::P2p)
            }
            PrefAction::ScheduleHysteresis => {
                self.schedule_p2p_hysteresis(room_link, stream_id);
                Ok(TransportMode::Sfu)
            }
        }
    }

    /// Stop either a `Browser` or `Obs` stream, tear down resources, and run post-stream room checks.
    pub async fn stop_stream(
        &self,
        room_link: &str,
        stream_id: &str,
        reason: &str,
    ) -> Result<(), MediaError> {
        let room = self.rooms.get_room_by_link(room_link)?;
        let session = room
            .streams()
            .remove(stream_id)
            .map(|(_, s)| s)
            .ok_or_else(|| MediaError::NotFound(format!("Stream {stream_id} not found")))?;

        self.teardown_session(room_link, session, reason).await;

        if let Err(e) = self.rooms.post_stream_ended_check(room_link).await {
            if !matches!(e, RoomError::RoomNotFound) {
                return Err(MediaError::Room(e));
            }
        }
        Ok(())
    }

    /// Clean up timers, proxy sessions, and upstream `liveion` state for an already-removed `StreamSession`
    /// without broadcasting `stream_ended` (used when `Rooms::leave_room` already emitted it).
    pub async fn cleanup_session_resources(&self, room_link: &str, session: &StreamSession) {
        self.cancel_room_timers(room_link);
        self.sfu_activated_at.remove(&session.stream_id);
        self.remove_proxy_sessions_for_stream(room_link, &session.stream_id);

        if let Some(resource) = session.liveion_resource.as_deref() {
            if let Err(e) = self.client.delete_session(resource).await {
                eprintln!(
                    "failed to delete liveion session '{}' for stream '{}' in room {}: {}",
                    resource, session.stream_id, room_link, e
                );
            }
        }
    }

    /// Tear down an already-removed `StreamSession`: kill `liveion`, drop proxies, broadcast `stream_ended`.
    pub async fn teardown_session(&self, room_link: &str, session: StreamSession, reason: &str) {
        self.cleanup_session_resources(room_link, &session).await;

        if let Ok(room) = self.rooms.get_room_by_link(room_link) {
            Self::broadcast_event(
                &room,
                ChatEvent::stream_ended(session.stream_id.clone(), reason.to_string()),
            )
            .await;

            if session.source == StreamSource::Browser
                && (reason == "host_transferred" || reason == "replaced")
            {
                Self::unicast_event(
                    &room,
                    session.publisher_id,
                    ChatEvent::rtc_force_stop(session.stream_id, reason.to_string()),
                )
                .await;
            }
        }
    }

    /// Evaluate P2P threshold or cancel pending SFU→P2P hysteresis when a viewer joins.
    pub async fn on_viewer_joined(&self, room_link: &str, viewer_id: i32) {
        let Ok(room) = self.rooms.get_room_by_link(room_link) else {
            return;
        };
        let Some(session) = room.active_stream() else {
            return;
        };
        if session.source != StreamSource::Browser || viewer_id == session.publisher_id {
            return;
        }
        let TransportPreference::Auto { p2p_max_viewers } = session.preference else {
            return;
        };

        let users = room.users();
        let viewer_count = Self::count_viewers(&users, session.publisher_id);
        let viewer_failed = session.p2p_failed_viewers.contains(&viewer_id);

        match session.transport_mode {
            TransportMode::Sfu => {
                if viewer_count > p2p_max_viewers as usize || viewer_failed {
                    self.cancel_timer(&self.hysteresis_tasks, room_link);
                }
            }
            TransportMode::P2p => {
                if viewer_count > p2p_max_viewers as usize {
                    self.trigger_sfu_cutover(&room, &session.stream_id, "threshold")
                        .await;
                } else if viewer_failed {
                    self.trigger_sfu_cutover(&room, &session.stream_id, "ice_fallback")
                        .await;
                }
            }
        }
    }

    /// Notify P2P publisher of departure, clear `p2p_failed_viewers`, and schedule SFU→P2P hysteresis.
    pub async fn on_viewer_left(&self, room_link: &str, viewer_id: i32) {
        let Ok(room) = self.rooms.get_room_by_link(room_link) else {
            return;
        };
        let Some(session) = room.active_stream() else {
            return;
        };

        session.p2p_failed_viewers.remove(&viewer_id);

        if viewer_id == session.publisher_id || session.source != StreamSource::Browser {
            return;
        }

        match session.transport_mode {
            TransportMode::P2p => {
                Self::unicast_event(
                    &room,
                    session.publisher_id,
                    ChatEvent::rtc_peer_leave(session.stream_id, viewer_id),
                )
                .await;
            }
            TransportMode::Sfu => {
                let users = room.users();
                if Self::is_p2p_recovery_eligible(&users, &session) {
                    self.schedule_p2p_hysteresis(room_link, &session.stream_id);
                }
            }
        }
    }

    /// Record a viewer P2P failure and trigger P2P→SFU cutover when `preference == Auto`.
    pub async fn on_p2p_failed(
        &self,
        room_link: &str,
        stream_id: &str,
        reporter_id: i32,
        _reason: &str,
    ) {
        let Ok(room) = self.rooms.get_room_by_link(room_link) else {
            return;
        };
        if room.contains_user(reporter_id).is_err() {
            return;
        }

        let action = {
            let Some(session) = room.streams().get(stream_id) else {
                return;
            };
            if session.source != StreamSource::Browser {
                return;
            }
            if reporter_id != session.publisher_id {
                session.p2p_failed_viewers.insert(reporter_id);
            }
            if matches!(session.preference, TransportPreference::Auto { .. }) {
                Some(session.transport_mode)
            } else {
                None
            }
        };

        match action {
            Some(TransportMode::P2p) => {
                self.trigger_sfu_cutover(&room, stream_id, "ice_fallback")
                    .await;
            }
            Some(TransportMode::Sfu) => {
                self.cancel_timer(&self.hysteresis_tasks, room_link);
            }
            None => {}
        }
    }

    /// Proxy WHIP SDP offer to `liveion`, register `ProxySession`, and complete stream start/cutover.
    pub async fn proxy_whip(
        &self,
        room_link: &str,
        host_id: i32,
        source: StreamSource,
        obs_token_ver: Option<u64>,
        sdp: Bytes,
        content_type: &str,
    ) -> Result<UpstreamResponse, MediaError> {
        let room = self.rooms.get_room_by_link(room_link)?;
        Self::verify_whip_auth(&room, host_id, source, obs_token_ver)?;

        let target_stream_id = StreamSession::stream_id_for(room_link, host_id, source);

        // Clean up conflicting streams or stale WHIP resources prior to upstream POST.
        let mut declared_browser_started_at: Option<DateTime<Utc>> = None;
        let mut replaced_any = false;
        match source {
            StreamSource::Obs => {
                for old in Self::drain_room_streams(&room) {
                    replaced_any = true;
                    self.teardown_session(room_link, old, "replaced").await;
                }
            }
            StreamSource::Browser => {
                let conflicting = Self::drain_other_streams(&room, &target_stream_id);
                for old in conflicting {
                    replaced_any = true;
                    self.teardown_session(room_link, old, "replaced").await;
                }
                let stale_resource = {
                    let mut entry = room.streams().get_mut(&target_stream_id);
                    if let Some(ref mut sess) = entry {
                        declared_browser_started_at = Some(sess.started_at);
                        if sess.preference == TransportPreference::P2pOnly {
                            drop(entry);
                            if replaced_any {
                                self.run_post_ended_check_best_effort(room_link).await;
                            }
                            return Err(MediaError::BadRequest(
                                "Stream preference is set to P2P-only".into(),
                            ));
                        }
                        sess.liveion_resource.take()
                    } else {
                        None
                    }
                };
                if let Some(old_res) = stale_resource {
                    self.remove_proxy_sessions_by_role(room_link, &target_stream_id, ProxyRole::Whip);
                    let _ = self.client.delete_session(&old_res).await;
                }
            }
        }

        let upstream = match self
            .client
            .post_whip(&target_stream_id, sdp, content_type)
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                self.cleanup_failed_whip(
                    room_link,
                    &target_stream_id,
                    source,
                    declared_browser_started_at,
                    replaced_any,
                )
                .await;
                return Err(err);
            }
        };
        let Some(upstream_location) = upstream.location else {
            self.cleanup_failed_whip(
                room_link,
                &target_stream_id,
                source,
                declared_browser_started_at,
                replaced_any,
            )
            .await;
            return Err(MediaError::Upstream(
                "liveion WHIP response missing Location".into(),
            ));
        };

        // Re-validate room/host/token after `.await` so revoked or stopped callers cannot create zombie streams.
        let room_still_valid = match self.rooms.get_room_by_link(room_link) {
            Ok(r) => {
                let auth_ok = Self::verify_whip_auth(&r, host_id, source, obs_token_ver).is_ok();
                let pref_ok = if source == StreamSource::Browser {
                    match (r.streams().get(&target_stream_id), declared_browser_started_at) {
                        (Some(s), Some(orig)) => {
                            s.started_at == orig && s.preference != TransportPreference::P2pOnly
                        }
                        (Some(s), None) => s.preference != TransportPreference::P2pOnly,
                        (None, Some(_)) => false,
                        (None, None) => true,
                    }
                } else {
                    true
                };
                auth_ok && pref_ok
            }
            Err(_) => false,
        };
        if !room_still_valid {
            let _ = self.client.delete_session(&upstream_location).await;
            self.cleanup_failed_whip(
                room_link,
                &target_stream_id,
                source,
                declared_browser_started_at,
                replaced_any,
            )
            .await;
            return Err(MediaError::Unauthorized(
                "Host or token invalidated while establishing WHIP ingest".into(),
            ));
        }

        let proxy_id = Uuid::new_v4().to_string();
        self.proxy_sessions.insert(
            proxy_id.clone(),
            ProxySession {
                upstream_location: upstream_location.clone(),
                room_link: room_link.to_string(),
                stream_id: target_stream_id.clone(),
                owner_user_id: host_id,
                role: ProxyRole::Whip,
                obs_token_ver,
            },
        );

        let cutover_reason = self
            .cutover_reasons
            .remove(room_link)
            .map(|(_, r)| r)
            .unwrap_or_else(|| "threshold".to_string());
        self.cancel_room_timers(room_link);

        let event_to_broadcast: Option<ChatEvent> = match source {
            StreamSource::Obs => {
                let session = StreamSession::new_obs(
                    target_stream_id.clone(),
                    host_id,
                    Some(upstream_location),
                );
                let started_at = session.started_at;
                room.streams().insert(target_stream_id.clone(), session);
                Some(ChatEvent::stream_started(
                    target_stream_id.clone(),
                    host_id,
                    StreamSource::Obs,
                    TransportMode::Sfu,
                    started_at,
                ))
            }
            StreamSource::Browser => {
                let mut existing = room.streams().get_mut(&target_stream_id);
                if let Some(ref mut sess) = existing {
                    let prev_mode = sess.transport_mode;
                    sess.transport_mode = TransportMode::Sfu;
                    sess.switching_to_sfu = false;
                    sess.liveion_resource = Some(upstream_location);
                    if prev_mode == TransportMode::P2p {
                        self.sfu_activated_at
                            .insert(target_stream_id.clone(), Utc::now());
                        Some(ChatEvent::stream_mode_changed(
                            target_stream_id.clone(),
                            TransportMode::Sfu,
                            cutover_reason,
                        ))
                    } else {
                        // Stream was pre-declared in Sfu mode; `started_at` begins when ingest goes live.
                        let now = Utc::now();
                        sess.started_at = now;
                        Some(ChatEvent::stream_started(
                            target_stream_id.clone(),
                            host_id,
                            StreamSource::Browser,
                            TransportMode::Sfu,
                            now,
                        ))
                    }
                } else {
                    drop(existing);
                    let mut session = StreamSession::new_browser(
                        target_stream_id.clone(),
                        host_id,
                        TransportPreference::ForceSfu,
                        TransportMode::Sfu,
                    );
                    session.liveion_resource = Some(upstream_location);
                    let started_at = session.started_at;
                    room.streams().insert(target_stream_id.clone(), session);
                    Some(ChatEvent::stream_started(
                        target_stream_id.clone(),
                        host_id,
                        StreamSource::Browser,
                        TransportMode::Sfu,
                        started_at,
                    ))
                }
            }
        };

        self.rooms.cancel_release_task(room_link);
        if let Some(ev) = event_to_broadcast {
            Self::broadcast_event(&room, ev).await;
        }

        // Re-evaluate Auto recovery if viewers departed while WHIP was pending or in flight.
        if source == StreamSource::Browser {
            let users = room.users();
            let should_schedule = room
                .streams()
                .get(&target_stream_id)
                .is_some_and(|sess| Self::is_p2p_recovery_eligible(&users, &sess));
            if should_schedule {
                self.schedule_p2p_hysteresis(room_link, &target_stream_id);
            }
        }

        let mut headers = upstream.headers;
        headers.push(("location".to_string(), format!("/rtc/session/{proxy_id}")));
        Ok(UpstreamResponse {
            status: upstream.status,
            headers,
            body: upstream.body,
        })
    }

    /// Proxy WHEP SDP offer for a room member when an active SFU ingest exists.
    pub async fn proxy_whep(
        &self,
        room_link: &str,
        user_id: i32,
        stream_id: Option<&str>,
        sdp: Bytes,
        content_type: &str,
    ) -> Result<UpstreamResponse, MediaError> {
        let room = self.rooms.get_room_by_link(room_link)?;
        room.contains_user(user_id)?;

        let session = match stream_id {
            Some(sid) => room
                .streams()
                .get(sid)
                .map(|e| e.value().clone())
                .ok_or_else(|| MediaError::NotFound(format!("Stream {sid} not found")))?,
            None => room
                .active_stream()
                .ok_or_else(|| MediaError::NotFound("No active stream in room".into()))?,
        };

        if session.transport_mode != TransportMode::Sfu || session.liveion_resource.is_none() {
            return Err(MediaError::NotFound(
                "No active SFU stream available for WHEP".into(),
            ));
        }

        let upstream = self
            .client
            .post_whep(&session.stream_id, sdp, content_type)
            .await?;
        let upstream_location = upstream
            .location
            .ok_or_else(|| MediaError::Upstream("liveion WHEP response missing Location".into()))?;

        let still_active = self
            .rooms
            .get_room_by_link(room_link)
            .ok()
            .is_some_and(|r| {
                r.contains_user(user_id).is_ok()
                    && r.streams().get(&session.stream_id).is_some_and(|s| {
                        s.transport_mode == TransportMode::Sfu
                            && s.liveion_resource.is_some()
                            && s.started_at == session.started_at
                    })
            });
        if !still_active {
            let _ = self.client.delete_session(&upstream_location).await;
            return Err(MediaError::NotFound(
                "Stream or room membership ended during WHEP setup".into(),
            ));
        }

        let proxy_id = Uuid::new_v4().to_string();
        self.proxy_sessions.insert(
            proxy_id.clone(),
            ProxySession {
                upstream_location,
                room_link: room_link.to_string(),
                stream_id: session.stream_id,
                owner_user_id: user_id,
                role: ProxyRole::Whep,
                obs_token_ver: None,
            },
        );

        let mut headers = upstream.headers;
        headers.push(("location".to_string(), format!("/rtc/session/{proxy_id}")));
        Ok(UpstreamResponse {
            status: upstream.status,
            headers,
            body: upstream.body,
        })
    }

    /// Forward Trickle ICE `PATCH` to `liveion` after verifying session owner and OBS token version.
    pub async fn proxy_session_patch(
        &self,
        proxy_id: &str,
        caller_id: i32,
        obs_token_ver: Option<u64>,
        body: Bytes,
        content_type: &str,
        if_match: Option<&str>,
    ) -> Result<UpstreamResponse, MediaError> {
        let session = self
            .lookup_proxy_session(proxy_id)
            .ok_or_else(|| MediaError::NotFound(format!("Proxy session {proxy_id} not found")))?;
        self.authorize_proxy_session(&session, caller_id, obs_token_ver, true)?;

        let upstream = self
            .client
            .patch_session(&session.upstream_location, body, content_type, if_match)
            .await?;

        Ok(UpstreamResponse {
            status: upstream.status,
            headers: upstream.headers,
            body: upstream.body,
        })
    }

    /// Forward `DELETE` to `liveion`, cleaning up active SFU stream & proxies on WHIP teardown.
    pub async fn proxy_session_delete(
        &self,
        proxy_id: &str,
        caller_id: i32,
        obs_token_ver: Option<u64>,
    ) -> Result<UpstreamResponse, MediaError> {
        let existing = self
            .lookup_proxy_session(proxy_id)
            .ok_or_else(|| MediaError::NotFound(format!("Proxy session {proxy_id} not found")))?;
        self.authorize_proxy_session(&existing, caller_id, obs_token_ver, false)?;

        let Some((_, session)) = self.proxy_sessions.remove(proxy_id) else {
            return Err(MediaError::NotFound(format!(
                "Proxy session {proxy_id} not found"
            )));
        };

        let mut ended_sfu_stream = false;
        if session.role == ProxyRole::Whip {
            if let Ok(room) = self.rooms.get_room_by_link(&session.room_link) {
                let matches_active_sfu = room
                    .streams()
                    .get(&session.stream_id)
                    .map(|s| {
                        s.transport_mode == TransportMode::Sfu
                            && s.liveion_resource.as_deref() == Some(&session.upstream_location)
                    })
                    .unwrap_or(false);
                if matches_active_sfu {
                    let removed = room.streams().remove_if(&session.stream_id, |_, s| {
                        s.transport_mode == TransportMode::Sfu
                            && s.liveion_resource.as_deref() == Some(&session.upstream_location)
                    });
                    if removed.is_some() {
                        ended_sfu_stream = true;
                        self.cancel_room_timers(&session.room_link);
                        self.sfu_activated_at.remove(&session.stream_id);
                        self.remove_proxy_sessions_for_stream(
                            &session.room_link,
                            &session.stream_id,
                        );
                    }
                } else if let Some(mut s) = room.streams().get_mut(&session.stream_id) {
                    // Already recovered to P2P; clearing the stale SFU resource preserves the live P2P stream.
                    if s.liveion_resource.as_deref() == Some(&session.upstream_location) {
                        s.liveion_resource = None;
                    }
                    self.sfu_activated_at.remove(&session.stream_id);
                }
            }
        }

        let upstream_res = self.client.delete_session(&session.upstream_location).await;

        if ended_sfu_stream {
            if let Ok(room) = self.rooms.get_room_by_link(&session.room_link) {
                Self::broadcast_event(
                    &room,
                    ChatEvent::stream_ended(
                        session.stream_id.clone(),
                        "publisher_closed".to_string(),
                    ),
                )
                .await;
            }
            self.run_post_ended_check_best_effort(&session.room_link).await;
        }

        let upstream = upstream_res?;
        if !upstream.status.is_success() {
            return Err(MediaError::UpstreamStatus(
                upstream.status,
                String::from_utf8_lossy(&upstream.body).into_owned(),
            ));
        }

        Ok(UpstreamResponse {
            status: upstream.status,
            headers: upstream.headers,
            body: upstream.body,
        })
    }

    async fn trigger_sfu_cutover(&self, room: &Room, stream_id: &str, reason: &str) {
        let room_link = room.share_link();
        let publisher_id = {
            let Some(mut session) = room.streams().get_mut(stream_id) else {
                return;
            };
            if session.source != StreamSource::Browser
                || session.transport_mode != TransportMode::P2p
                || session.switching_to_sfu
            {
                return;
            }
            session.switching_to_sfu = true;
            session.publisher_id
        };

        self.cancel_timer(&self.hysteresis_tasks, &room_link);
        self.cutover_reasons
            .insert(room_link.clone(), reason.to_string());

        let svc = self.clone();
        let link = room_link.clone();
        let sid = stream_id.to_string();
        let timeout = self.sfu_cutover_timeout;
        Self::schedule_timer(
            &self.cutover_tasks,
            &self.timer_seq,
            &room_link,
            move |timer_gen| async move {
                tokio::time::sleep(timeout).await;
                if !Self::take_timer_if_gen(&svc.cutover_tasks, &link, timer_gen) {
                    return;
                }
                if let Ok(r) = svc.rooms.get_room_by_link(&link) {
                    if let Some(mut s) = r.streams().get_mut(&sid) {
                        if s.transport_mode == TransportMode::P2p && s.switching_to_sfu {
                            s.switching_to_sfu = false;
                        }
                    }
                }
                svc.cutover_reasons.remove(&link);
            },
        );

        Self::unicast_event(
            room,
            publisher_id,
            ChatEvent::rtc_prepare_sfu(
                stream_id.to_string(),
                reason.to_string(),
                format!("/rtc/whip/{room_link}"),
            ),
        )
        .await;
    }

    fn schedule_p2p_hysteresis(&self, room_link: &str, stream_id: &str) {
        let svc = self.clone();
        let link = room_link.to_string();
        let sid = stream_id.to_string();
        let delay = self.p2p_hysteresis;

        Self::schedule_timer(
            &self.hysteresis_tasks,
            &self.timer_seq,
            room_link,
            move |timer_gen| async move {
                tokio::time::sleep(delay).await;
                if !Self::take_timer_if_gen(&svc.hysteresis_tasks, &link, timer_gen) {
                    return;
                }
                let Ok(room) = svc.rooms.get_room_by_link(&link) else {
                    return;
                };
                let users = room.users();
                let switched = {
                    let Some(mut session) = room.streams().get_mut(&sid) else {
                        return;
                    };
                    if !Self::is_p2p_recovery_eligible(&users, &session) {
                        return;
                    }
                    session.transport_mode = TransportMode::P2p;
                    session.switching_to_sfu = false;
                    session.stream_id.clone()
                };

                svc.sfu_activated_at.remove(&switched);
                Self::broadcast_event(
                    &room,
                    ChatEvent::stream_mode_changed(
                        switched,
                        TransportMode::P2p,
                        "viewer_recovered".to_string(),
                    ),
                )
                .await;
            },
        );
    }

    fn verify_whip_auth(
        room: &Room,
        host_id: i32,
        source: StreamSource,
        obs_token_ver: Option<u64>,
    ) -> Result<(), MediaError> {
        if room.host_id() != host_id {
            return Err(MediaError::Forbidden(
                "Only the room host can publish WHIP".into(),
            ));
        }
        match source {
            StreamSource::Obs => {
                if obs_token_ver != Some(room.obs_token_version()) {
                    return Err(MediaError::Unauthorized(
                        "Invalid or invalidated OBS publish token".into(),
                    ));
                }
            }
            StreamSource::Browser => {
                if obs_token_ver.is_some() {
                    return Err(MediaError::Forbidden(
                        "OBS publish token cannot publish a browser stream".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn authorize_proxy_session(
        &self,
        session: &ProxySession,
        caller_id: i32,
        obs_token_ver: Option<u64>,
        require_room_exists: bool,
    ) -> Result<(), MediaError> {
        if session.owner_user_id != caller_id {
            return Err(MediaError::Forbidden(
                "Caller does not own this proxy session".into(),
            ));
        }

        let room_res = self.rooms.get_room_by_link(&session.room_link);
        match session.obs_token_ver {
            Some(session_ver) => {
                let current_ver = match room_res {
                    Ok(room) => room.obs_token_version(),
                    Err(e) if require_room_exists => return Err(MediaError::Room(e)),
                    Err(_) => session_ver,
                };
                if obs_token_ver != Some(current_ver) || session_ver != current_ver {
                    return Err(MediaError::Unauthorized(
                        "OBS token has expired or been reset".into(),
                    ));
                }
            }
            None => {
                if require_room_exists {
                    room_res?;
                }
                if obs_token_ver.is_some() {
                    return Err(MediaError::Forbidden(
                        "OBS token cannot access a non-OBS proxy session".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn initial_mode_for(preference: TransportPreference, viewer_count: usize) -> TransportMode {
        match preference {
            TransportPreference::ForceSfu => TransportMode::Sfu,
            TransportPreference::P2pOnly => TransportMode::P2p,
            TransportPreference::Auto { p2p_max_viewers } => {
                if viewer_count <= p2p_max_viewers as usize {
                    TransportMode::P2p
                } else {
                    TransportMode::Sfu
                }
            }
        }
    }

    fn is_p2p_recovery_eligible(users: &[i32], session: &StreamSession) -> bool {
        if session.source != StreamSource::Browser
            || session.transport_mode != TransportMode::Sfu
            || session.liveion_resource.is_none()
        {
            return false;
        }
        let TransportPreference::Auto { p2p_max_viewers } = session.preference else {
            return false;
        };
        let viewer_count = Self::count_viewers(users, session.publisher_id);
        viewer_count <= p2p_max_viewers as usize && !Self::has_failed_viewer_online(users, session)
    }

    async fn cleanup_failed_whip(
        &self,
        room_link: &str,
        target_stream_id: &str,
        source: StreamSource,
        declared_browser_started_at: Option<DateTime<Utc>>,
        replaced_any: bool,
    ) {
        let mut removed_stillborn = false;
        if source == StreamSource::Browser {
            if let Some(orig_started_at) = declared_browser_started_at {
                if let Ok(room) = self.rooms.get_room_by_link(room_link) {
                    removed_stillborn = room
                        .streams()
                        .remove_if(target_stream_id, |_, s| {
                            s.transport_mode == TransportMode::Sfu
                                && s.liveion_resource.is_none()
                                && s.started_at == orig_started_at
                        })
                        .is_some();
                }
            }
        }
        if replaced_any || removed_stillborn {
            self.run_post_ended_check_best_effort(room_link).await;
        }
    }

    pub(crate) async fn run_post_ended_check_best_effort(&self, room_link: &str) {
        if let Err(e) = self.rooms.post_stream_ended_check(room_link).await {
            if !matches!(e, RoomError::RoomNotFound) {
                eprintln!(
                    "post_stream_ended_check error in room {}: {}",
                    room_link, e
                );
            }
        }
    }

    fn count_viewers(users: &[i32], publisher_id: i32) -> usize {
        users.iter().filter(|&&uid| uid != publisher_id).count()
    }

    fn has_failed_viewer_online(users: &[i32], session: &StreamSession) -> bool {
        users
            .iter()
            .filter(|&&uid| uid != session.publisher_id)
            .any(|uid| session.p2p_failed_viewers.contains(uid))
    }

    fn drain_room_streams(room: &Room) -> Vec<StreamSession> {
        let keys: Vec<String> = room.streams().iter().map(|e| e.key().clone()).collect();
        keys.into_iter()
            .filter_map(|k| room.streams().remove(&k).map(|(_, s)| s))
            .collect()
    }

    fn drain_other_streams(room: &Room, keep_stream_id: &str) -> Vec<StreamSession> {
        let keys: Vec<String> = room
            .streams()
            .iter()
            .filter(|e| e.key() != keep_stream_id)
            .map(|e| e.key().clone())
            .collect();
        keys.into_iter()
            .filter_map(|k| room.streams().remove(&k).map(|(_, s)| s))
            .collect()
    }

    pub(crate) fn remove_proxy_sessions_for_stream(&self, room_link: &str, stream_id: &str) {
        self.proxy_sessions
            .retain(|_, s| !(s.room_link == room_link && s.stream_id == stream_id));
    }

    fn remove_proxy_sessions_by_role(&self, room_link: &str, stream_id: &str, role: ProxyRole) {
        self.proxy_sessions.retain(|_, s| {
            !(s.room_link == room_link && s.stream_id == stream_id && s.role == role)
        });
    }

    pub(crate) fn cancel_room_timers(&self, room_link: &str) {
        self.cancel_timer(&self.hysteresis_tasks, room_link);
        self.cancel_timer(&self.cutover_tasks, room_link);
        self.cutover_reasons.remove(room_link);
    }

    fn cancel_timer(&self, map: &DashMap<String, (u64, JoinHandle<()>)>, room_link: &str) {
        if let Some((_, (_, handle))) = map.remove(room_link) {
            handle.abort();
        }
    }

    fn schedule_timer<F, Fut>(
        map: &DashMap<String, (u64, JoinHandle<()>)>,
        seq: &AtomicU64,
        room_link: &str,
        make_fut: F,
    ) where
        F: FnOnce(u64) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let timer_gen = seq.fetch_add(1, Ordering::Relaxed) + 1;
        // Hold the shard lock across `tokio::spawn` + insert so a fast timer cannot race `take_timer_if_gen`.
        match map.entry(room_link.to_string()) {
            Entry::Vacant(e) => {
                let handle = tokio::spawn(make_fut(timer_gen));
                e.insert((timer_gen, handle));
            }
            Entry::Occupied(mut e) => {
                let handle = tokio::spawn(make_fut(timer_gen));
                let (_, old) = e.insert((timer_gen, handle));
                old.abort();
            }
        }
    }

    fn take_timer_if_gen(
        map: &DashMap<String, (u64, JoinHandle<()>)>,
        room_link: &str,
        timer_gen: u64,
    ) -> bool {
        map.remove_if(room_link, |_, (stored_gen, _)| *stored_gen == timer_gen)
            .is_some()
    }

    pub(crate) async fn broadcast_event(room: &Room, event: ChatEvent) {
        if let Err(e) = room.sync_event(-1, event).await {
            eprintln!(
                "media broadcast send loss in room {}: {}",
                room.share_link(),
                e
            );
        }
    }

    pub(crate) async fn unicast_event(room: &Room, target_user_id: i32, event: ChatEvent) {
        let signal = ChatSignal::event(gen_id(), -1, event);
        if let Err(e) = room.send_to_user(target_user_id, signal).await {
            eprintln!(
                "media unicast send loss to user {} in room {}: {}",
                target_user_id,
                room.share_link(),
                e
            );
        }
    }
}
