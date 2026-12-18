use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::service::media::{StreamSource, TransportMode};

/// Broadcast when a new live stream starts (or completes SFU WHIP ingest).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamStarted {
    pub stream_id: String,
    pub publisher_id: i32,
    pub source: StreamSource,
    pub transport_mode: TransportMode,
    pub started_at: DateTime<Utc>,
}

/// Broadcast when a stream switches between `p2p` and `sfu`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamModeChanged {
    pub stream_id: String,
    pub transport_mode: TransportMode,
    pub reason: String,
}

/// Broadcast when an active stream ends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamEnded {
    pub stream_id: String,
    pub reason: String,
}

/// Broadcast when the room cover image is updated or cleared.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomCoverUpdated {
    pub cover_url: Option<String>,
}

/// Unicast to host instructing them to start WHIP ingest before SFU cutover.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtcPrepareSfu {
    pub stream_id: String,
    pub reason: String,
    pub whip_url: String,
}

/// Unicast to P2P publisher when a viewer is ready to receive an offer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtcPeerJoin {
    pub stream_id: String,
    pub viewer_id: i32,
}

/// Unicast to P2P publisher when a viewer disconnects.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtcPeerLeave {
    pub stream_id: String,
    pub viewer_id: i32,
}

/// Unicast WebRTC SDP offer relayed by server with authenticated `from_user_id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtcOffer {
    pub stream_id: String,
    pub from_user_id: i32,
    pub target_user_id: i32,
    pub sdp: String,
}

/// Unicast WebRTC SDP answer relayed by server with authenticated `from_user_id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtcAnswer {
    pub stream_id: String,
    pub from_user_id: i32,
    pub target_user_id: i32,
    pub sdp: String,
}

/// Unicast WebRTC ICE candidate relayed by server with authenticated `from_user_id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtcIce {
    pub stream_id: String,
    pub from_user_id: i32,
    pub target_user_id: i32,
    pub candidate: serde_json::Value,
}

/// Unicast to an old browser publisher instructing local capture/publish teardown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RtcForceStop {
    pub stream_id: String,
    pub reason: String,
}

/// Client-to-server WebRTC signaling payloads (`t: "5"`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "ev", content = "d")]
pub enum ClientRtcSignal {
    #[serde(rename = "rtc_viewer_ready")]
    RtcViewerReady(ClientRtcViewerReady),
    #[serde(rename = "rtc_offer")]
    RtcOffer(ClientRtcOffer),
    #[serde(rename = "rtc_answer")]
    RtcAnswer(ClientRtcAnswer),
    #[serde(rename = "rtc_ice")]
    RtcIce(ClientRtcIce),
    #[serde(rename = "rtc_p2p_failed")]
    RtcP2pFailed(ClientRtcP2pFailed),
}

/// Viewer readiness notification sent to request a P2P offer from the publisher.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientRtcViewerReady {
    pub stream_id: String,
}

/// Client-originated WebRTC SDP offer targeting a peer in the same room.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientRtcOffer {
    pub stream_id: String,
    pub target_user_id: i32,
    pub sdp: String,
}

/// Client-originated WebRTC SDP answer targeting a peer in the same room.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientRtcAnswer {
    pub stream_id: String,
    pub target_user_id: i32,
    pub sdp: String,
}

/// Client-originated ICE candidate targeting a peer in the same room.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientRtcIce {
    pub stream_id: String,
    pub target_user_id: i32,
    pub candidate: serde_json::Value,
}

/// Client report that a P2P connection failed ICE or timed out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientRtcP2pFailed {
    pub stream_id: String,
    pub reason: String,
}
