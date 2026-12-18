use std::sync::Arc;
use chrono::{DateTime, Utc};
use serde::Serialize;
use crate::config::IceServerConfig;
use crate::repository::Repository;
use crate::service::media::StreamSummary;
use crate::service::room::{Room, RoomError};

#[derive(Serialize, Debug)]
pub struct RoomResp {
    name:        String,
    hosting:     bool,
    host_id:     i32,
    host_name:   String,
    share_link:  String,
    member_cnt:  usize,
    created_at:  DateTime<Utc>,
    is_live:     bool,
    cover_url:   Option<String>,
    streams:     Vec<StreamSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ice_servers: Option<Vec<IceServerConfig>>,
}

impl RoomResp {
    pub async fn from(room: Room, user_id: i32, repo: Arc<dyn Repository>) -> Result<Self, RoomError> {
        let share_link = room.share_link();
        let cover_url = room
            .cover()
            .map(|c| format!("/room/{share_link}/cover?v={}", c.etag));
        Ok(Self {
            name:       room.name(),
            host_id:    room.host_id(),
            host_name:  room.host_name(repo).await?,
            share_link,
            created_at: room.created_at(),
            member_cnt: room.user_len(),
            hosting:    room.host_id() == user_id,
            is_live:    room.has_active_streams(),
            cover_url,
            streams:    room.stream_summaries(),
            ice_servers: None,
        })
    }

    /// Attach public ICE server configuration for `/room/detail` responses.
    pub fn with_ice_servers(mut self, ice_servers: Vec<IceServerConfig>) -> Self {
        self.ice_servers = Some(ice_servers);
        self
    }
}
