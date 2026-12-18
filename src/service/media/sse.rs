use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use futures::StreamExt;
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::model::chat::Event as ChatEvent;
use super::state_machine::MediaService;
use super::types::{StreamSession, TransportMode};

const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[allow(dead_code)]
impl MediaService {
    /// Reconcile active SFU streams in all rooms against `liveion`'s active stream ID snapshot.
    pub async fn reconcile_sse_snapshot(&self, active_liveion_stream_ids: &HashSet<String>) {
        let rooms = self.rooms.all_rooms();
        let grace = chrono::Duration::from_std(self.sse_grace)
            .unwrap_or_else(|_| chrono::Duration::seconds(3));
        let now = Utc::now();

        for room in rooms {
            let room_link = room.share_link();
            let sessions: Vec<StreamSession> =
                room.streams().iter().map(|e| e.value().clone()).collect();

            for session in sessions {
                if session.transport_mode != TransportMode::Sfu
                    || session.liveion_resource.is_none()
                    || active_liveion_stream_ids.contains(&session.stream_id)
                {
                    continue;
                }

                let grace_anchor = self
                    .sfu_activated_at
                    .get(&session.stream_id)
                    .map(|t| *t.value())
                    .unwrap_or(session.started_at);
                if now.signed_duration_since(grace_anchor) <= grace {
                    continue;
                }

                let removed = room.streams().remove_if(&session.stream_id, |_, cur| {
                    cur.transport_mode == TransportMode::Sfu
                        && cur.liveion_resource == session.liveion_resource
                        && cur.started_at == session.started_at
                });

                if let Some((_, removed_session)) = removed {
                    self.cancel_room_timers(&room_link);
                    self.sfu_activated_at.remove(&removed_session.stream_id);
                    self.remove_proxy_sessions_for_stream(&room_link, &removed_session.stream_id);

                    Self::broadcast_event(
                        &room,
                        ChatEvent::stream_ended(
                            removed_session.stream_id,
                            "source_disconnected".to_string(),
                        ),
                    )
                    .await;

                    self.run_post_ended_check_best_effort(&room_link).await;
                }
            }
        }
    }

    /// Spawn the background `liveion` SSE stream synchronizer with exponential backoff (`1s..10s`).
    pub fn spawn_sse_sync(&self) -> JoinHandle<()> {
        let svc = self.clone();
        tokio::spawn(async move {
            let mut backoff = INITIAL_BACKOFF;
            loop {
                let mut received_snapshot = false;
                match svc.client.connect_sse_streams().await {
                    Ok(resp) if resp.status().is_success() => {
                        if let Err(e) = svc
                            .consume_sse_response(resp, &mut received_snapshot)
                            .await
                        {
                            eprintln!("liveion SSE stream error: {e}");
                        }
                    }
                    Ok(resp) => {
                        eprintln!("liveion SSE returned unexpected status {}", resp.status());
                    }
                    Err(e) => {
                        eprintln!("liveion SSE connection failed: {e}");
                    }
                }

                if received_snapshot {
                    backoff = INITIAL_BACKOFF;
                }
                tokio::time::sleep(backoff).await;
                if !received_snapshot {
                    backoff = next_backoff(backoff);
                }
            }
        })
    }

    async fn consume_sse_response(
        &self,
        resp: reqwest::Response,
        received_snapshot: &mut bool,
    ) -> Result<(), String> {
        let mut byte_stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut data_buf = String::new();
        let mut event_name: Option<String> = None;

        while let Some(chunk_res) = byte_stream.next().await {
            let chunk = chunk_res.map_err(|e| e.to_string())?;
            buf.extend_from_slice(&chunk);

            if buf.len() > MAX_LINE_BYTES {
                buf.clear();
                data_buf.clear();
                return Err("SSE line exceeded maximum buffer size".into());
            }

            while let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
                let mut line_bytes: Vec<u8> = buf.drain(..=nl_pos).collect();
                // Strip trailing '\n' and optional '\r'.
                if line_bytes.last() == Some(&b'\n') {
                    line_bytes.pop();
                }
                if line_bytes.last() == Some(&b'\r') {
                    line_bytes.pop();
                }
                let line = String::from_utf8_lossy(&line_bytes);

                if line.is_empty() {
                    if !data_buf.is_empty() && is_snapshot_event(event_name.as_deref()) {
                        if let Some(active_ids) = parse_sse_stream_ids(&data_buf) {
                            *received_snapshot = true;
                            self.reconcile_sse_snapshot(&active_ids).await;
                        }
                    }
                    data_buf.clear();
                    event_name = None;
                } else if line.starts_with(':') {
                    continue;
                } else if let Some(rest) = line.strip_prefix("event:") {
                    let val = rest.strip_prefix(' ').unwrap_or(rest).trim();
                    event_name = if val.is_empty() {
                        None
                    } else {
                        Some(val.to_string())
                    };
                } else if let Some(rest) = line.strip_prefix("data:") {
                    let val = rest.strip_prefix(' ').unwrap_or(rest);
                    if !data_buf.is_empty() {
                        data_buf.push('\n');
                    }
                    data_buf.push_str(val);
                }
            }
        }
        Ok(())
    }
}

fn is_snapshot_event(event_name: Option<&str>) -> bool {
    match event_name {
        None => true,
        Some(name) => {
            name.eq_ignore_ascii_case("message")
                || name.eq_ignore_ascii_case("streams")
                || name.eq_ignore_ascii_case("snapshot")
        }
    }
}

fn next_backoff(current: Duration) -> Duration {
    (current.saturating_mul(2)).min(MAX_BACKOFF)
}

/// Extract active stream IDs from `liveion` SSE JSON payloads (array or map/wrapper object).
pub(crate) fn parse_sse_stream_ids(data: &str) -> Option<HashSet<String>> {
    let val: Value = serde_json::from_str(data.trim()).ok()?;
    extract_stream_ids_from_value(&val)
}

fn extract_stream_ids_from_value(val: &Value) -> Option<HashSet<String>> {
    match val {
        Value::Array(items) => {
            let mut ids = HashSet::new();
            for item in items {
                match item {
                    Value::String(id) => {
                        ids.insert(id.clone());
                    }
                    Value::Object(obj) => {
                        if is_inactive_publish(obj.get("publish")) {
                            continue;
                        }
                        if let Some(id) = obj
                            .get("id")
                            .or_else(|| obj.get("stream_id"))
                            .or_else(|| obj.get("stream"))
                            .and_then(|v| v.as_str())
                        {
                            ids.insert(id.to_string());
                        }
                    }
                    _ => return None,
                }
            }
            Some(ids)
        }
        Value::Object(map) => {
            if map.contains_key("error") {
                return None;
            }
            if let Some(inner) = map.get("streams").or_else(|| map.get("data")) {
                return extract_stream_ids_from_value(inner);
            }
            if let Some(id) = map.get("id").and_then(|v| v.as_str()) {
                let mut ids = HashSet::new();
                if !is_inactive_publish(map.get("publish")) {
                    ids.insert(id.to_string());
                }
                return Some(ids);
            }
            // Treat as `{ stream_id: { ... } }` only if empty or values look like stream entries.
            if !map.is_empty()
                && !map
                    .values()
                    .all(|v| matches!(v, Value::Object(_) | Value::Bool(_) | Value::Null))
            {
                return None;
            }
            let mut ids = HashSet::new();
            for (stream_id, info) in map {
                match info {
                    Value::Null | Value::Bool(false) => {}
                    Value::Object(obj) if is_inactive_publish(obj.get("publish")) => {}
                    _ => {
                        ids.insert(stream_id.clone());
                    }
                }
            }
            Some(ids)
        }
        _ => None,
    }
}

fn is_inactive_publish(publish: Option<&Value>) -> bool {
    match publish {
        Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::Number(n)) => n.as_u64() == Some(0),
        Some(Value::Array(arr)) => arr.is_empty(),
        Some(Value::Object(obj)) => match obj.get("sessions") {
            Some(Value::Array(sessions)) => {
                sessions.is_empty()
                    || sessions.iter().all(|s| {
                        matches!(
                            s.get("state").and_then(|v| v.as_str()),
                            Some("closed" | "failed")
                        )
                    })
            }
            _ => false,
        },
        _ => false,
    }
}
