use std::sync::Arc;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use dashmap::DashSet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Origin of a live media stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamSource {
    Browser,
    Obs,
}

impl StreamSource {
    /// Canonical lowercase suffix used in stream IDs.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Obs => "obs",
        }
    }
}

/// Active media transport path for a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    P2p,
    Sfu,
}

/// Host-selected transport policy for browser streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum TransportPreference {
    Auto { p2p_max_viewers: u8 },
    ForceSfu,
    P2pOnly,
}

/// Public stream metadata included in room HTTP responses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamSummary {
    pub stream_id: String,
    pub publisher_id: i32,
    pub source: StreamSource,
    pub transport_mode: TransportMode,
    pub started_at: DateTime<Utc>,
}

/// In-memory state of an active live stream inside a room.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct StreamSession {
    pub stream_id: String,
    pub publisher_id: i32,
    pub source: StreamSource,
    pub preference: TransportPreference,
    pub transport_mode: TransportMode,
    pub switching_to_sfu: bool,
    pub liveion_resource: Option<String>,
    pub p2p_failed_viewers: Arc<DashSet<i32>>,
    pub started_at: DateTime<Utc>,
}

#[allow(dead_code)]
impl StreamSession {
    /// Build the canonical stream identifier `{room_link}__{publisher_id}__{browser|obs}`.
    pub fn stream_id_for(room_link: &str, publisher_id: i32, source: StreamSource) -> String {
        format!("{room_link}__{publisher_id}__{}", source.as_str())
    }

    /// Create a new browser-published stream session.
    pub fn new_browser(
        stream_id: String,
        publisher_id: i32,
        preference: TransportPreference,
        transport_mode: TransportMode,
    ) -> Self {
        Self {
            stream_id,
            publisher_id,
            source: StreamSource::Browser,
            preference,
            transport_mode,
            switching_to_sfu: false,
            liveion_resource: None,
            p2p_failed_viewers: Arc::new(DashSet::new()),
            started_at: Utc::now(),
        }
    }

    /// Create a new OBS-published stream session (always SFU).
    pub fn new_obs(
        stream_id: String,
        publisher_id: i32,
        liveion_resource: Option<String>,
    ) -> Self {
        Self {
            stream_id,
            publisher_id,
            source: StreamSource::Obs,
            preference: TransportPreference::ForceSfu,
            transport_mode: TransportMode::Sfu,
            switching_to_sfu: false,
            liveion_resource,
            p2p_failed_viewers: Arc::new(DashSet::new()),
            started_at: Utc::now(),
        }
    }

    /// Project this session into a serializable `StreamSummary`.
    pub fn summary(&self) -> StreamSummary {
        StreamSummary {
            stream_id: self.stream_id.clone(),
            publisher_id: self.publisher_id,
            source: self.source,
            transport_mode: self.transport_mode,
            started_at: self.started_at,
        }
    }
}

/// In-memory cover image cached on a `Room`.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct RoomCover {
    pub bytes: Bytes,
    pub content_type: String,
    pub etag: String,
    pub updated_at: DateTime<Utc>,
}

#[allow(dead_code)]
impl RoomCover {
    /// Create a new cover image with a fresh random ETag and current timestamp.
    pub fn new(bytes: Bytes, content_type: impl Into<String>) -> Self {
        Self {
            bytes,
            content_type: content_type.into(),
            etag: Uuid::new_v4().simple().to_string(),
            updated_at: Utc::now(),
        }
    }
}
