mod join;
mod leave;
mod message;
mod transfer;
mod room_name_updated;
pub mod media;

pub use join::Join;
pub use leave::Leave;
pub use message::Message;
pub use transfer::Transfer;
pub use room_name_updated::RoomNameUpdated;
pub use media::*;

use chrono::{DateTime, Utc};
use serde::{ Deserialize, Serialize };
use crate::service::media::{StreamSource, TransportMode};
use super::{ DirectedPayload, Direction };

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ev", content = "d")]
pub enum Event {
    #[serde(rename = "join")]
    Join(Join),
    #[serde(rename = "leave")]
    Leave(Leave),
    #[serde(rename = "transfer")]
    Transfer(Transfer),
    #[serde(rename = "chat")]
    Chat(Message),
    #[serde(rename = "room_name_updated")]
    RoomNameUpdated(RoomNameUpdated),
    #[serde(rename = "stream_started")]
    StreamStarted(StreamStarted),
    #[serde(rename = "stream_mode_changed")]
    StreamModeChanged(StreamModeChanged),
    #[serde(rename = "stream_ended")]
    StreamEnded(StreamEnded),
    #[serde(rename = "room_cover_updated")]
    RoomCoverUpdated(RoomCoverUpdated),
    #[serde(rename = "rtc_prepare_sfu")]
    RtcPrepareSfu(RtcPrepareSfu),
    #[serde(rename = "rtc_peer_join")]
    RtcPeerJoin(RtcPeerJoin),
    #[serde(rename = "rtc_peer_leave")]
    RtcPeerLeave(RtcPeerLeave),
    #[serde(rename = "rtc_offer")]
    RtcOffer(RtcOffer),
    #[serde(rename = "rtc_answer")]
    RtcAnswer(RtcAnswer),
    #[serde(rename = "rtc_ice")]
    RtcIce(RtcIce),
    #[serde(rename = "rtc_force_stop")]
    RtcForceStop(RtcForceStop),
}

#[allow(dead_code)]
impl Event {
    pub fn join(user_id: i32, capacity: usize) -> Self {
        Self::Join(Join { user_id, capacity })
    }

    pub fn leave(user_id: i32, capacity: usize) -> Self {
        Self::Leave(Leave { user_id, capacity })
    }
    
    pub fn chat(msg: Message) -> Self {
        Self::Chat(msg)
    }
    
    pub fn transfer(host_id: i32) -> Self {
        Self::Transfer(Transfer { host_id })
    }
    
    pub fn room_name_updated(new_name: String, updater_id: i32, updater_name: String) -> Self {
        Self::RoomNameUpdated(RoomNameUpdated { 
            new_name, 
            updater_id, 
            updater_name 
        })
    }

    pub fn stream_started(
        stream_id: String,
        publisher_id: i32,
        source: StreamSource,
        transport_mode: TransportMode,
        started_at: DateTime<Utc>,
    ) -> Self {
        Self::StreamStarted(StreamStarted {
            stream_id,
            publisher_id,
            source,
            transport_mode,
            started_at,
        })
    }

    pub fn stream_mode_changed(
        stream_id: String,
        transport_mode: TransportMode,
        reason: String,
    ) -> Self {
        Self::StreamModeChanged(StreamModeChanged {
            stream_id,
            transport_mode,
            reason,
        })
    }

    pub fn stream_ended(stream_id: String, reason: String) -> Self {
        Self::StreamEnded(StreamEnded { stream_id, reason })
    }

    pub fn room_cover_updated(cover_url: Option<String>) -> Self {
        Self::RoomCoverUpdated(RoomCoverUpdated { cover_url })
    }

    pub fn rtc_prepare_sfu(stream_id: String, reason: String, whip_url: String) -> Self {
        Self::RtcPrepareSfu(RtcPrepareSfu {
            stream_id,
            reason,
            whip_url,
        })
    }

    pub fn rtc_peer_join(stream_id: String, viewer_id: i32) -> Self {
        Self::RtcPeerJoin(RtcPeerJoin {
            stream_id,
            viewer_id,
        })
    }

    pub fn rtc_peer_leave(stream_id: String, viewer_id: i32) -> Self {
        Self::RtcPeerLeave(RtcPeerLeave {
            stream_id,
            viewer_id,
        })
    }

    pub fn rtc_offer(
        stream_id: String,
        from_user_id: i32,
        target_user_id: i32,
        sdp: String,
    ) -> Self {
        Self::RtcOffer(RtcOffer {
            stream_id,
            from_user_id,
            target_user_id,
            sdp,
        })
    }

    pub fn rtc_answer(
        stream_id: String,
        from_user_id: i32,
        target_user_id: i32,
        sdp: String,
    ) -> Self {
        Self::RtcAnswer(RtcAnswer {
            stream_id,
            from_user_id,
            target_user_id,
            sdp,
        })
    }

    pub fn rtc_ice(
        stream_id: String,
        from_user_id: i32,
        target_user_id: i32,
        candidate: serde_json::Value,
    ) -> Self {
        Self::RtcIce(RtcIce {
            stream_id,
            from_user_id,
            target_user_id,
            candidate,
        })
    }

    pub fn rtc_force_stop(stream_id: String, reason: String) -> Self {
        Self::RtcForceStop(RtcForceStop { stream_id, reason })
    }
}

impl DirectedPayload for Event {
    fn dir(&self) -> Direction {
        Direction::ToClient
    }
}