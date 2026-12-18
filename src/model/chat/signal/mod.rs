mod handshake;
mod ping;
mod event;

pub use handshake::{HandShake, HandShakeACK};
pub use ping::{Ping, Pong};
pub use event::{ClientRtcSignal, Event, Message};

use serde::{Deserialize, Serialize};
use super::{Author};

use std::sync::atomic::AtomicI32;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signal {
    id:         i32,
    #[serde(rename = "a")]
    author:     Author,
    #[serde(flatten)]
    payload:    Payload,
}

impl Signal {
    pub fn new(id: i32, author: impl Into<Author>, payload: Payload) -> Self {
        Self {
            id,
            author: author.into(),
            payload,
        }
    }
    
    pub fn sys(id: i32, payload: Payload) -> Self {
        Self::new(id, Author::System, payload)
    }
    
    pub fn event(id: i32, author: impl Into<Author>, event: Event) -> Self {
        Self::new(id, author, Payload::Event(event))
    }
    
    pub fn payload(&self) -> &Payload {
        &self.payload
    }
    
    pub fn author(&self) -> Author {
        self.author
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", content = "p")]
pub enum Payload {
    #[serde(rename = "0")]
    HandShake(HandShake),
    #[serde(rename = "1")]
    HandShakeACK(HandShakeACK),
    #[serde(rename = "2")]
    Ping(Ping),
    #[serde(rename = "3")]
    Pong(Pong),
    #[serde(rename = "4")]
    Event(Event),
    #[serde(rename = "5")]
    RtcClient(ClientRtcSignal),
}

impl Payload {
    pub fn ping(id: i32, sn: i32) -> Self {
        Self::Ping(Ping::new(id, sn))
    }
    pub fn pong(ping: &Ping) -> Self {
        Self::Pong(Pong::new(ping.id, ping.sn))
    }
    
    pub fn is_chat(&self) -> bool {
        if let Payload::Event(Event::Chat(_)) = self {
            return true;
        }
        false
    }
}

#[test]
fn test() {
    let signal = Signal {
        id: 1,
        author: Author::User(1),
        payload: Payload::HandShake(HandShake {
            id: 1,
            sn: 1,
        }),
    };
    
    println!("{}", serde_json::to_string(&signal).unwrap());
}

#[derive(Debug, Clone, Copy)]
pub enum Direction {
    ToServer,
    ToClient,
}
impl Serialize for Direction {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: serde::Serializer {
        serializer.serialize_u8(*self as u8)
    }
}
impl<'de> Deserialize<'de> for Direction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error> where D: serde::Deserializer<'de> {
        let u8 = u8::deserialize(deserializer)?;
        match u8 {
            0 => Ok(Direction::ToServer),
            1 => Ok(Direction::ToClient),
            _ => Err(serde::de::Error::custom("Invalid direction")),
        }
    }
}

pub trait DirectedPayload: Serialize + Deserialize<'static> {
    fn dir(&self) -> Direction;
}

#[cfg(test)]
mod media_signal_tests {
    use super::*;
    use crate::service::media::{StreamSource, TransportMode};
    use chrono::{TimeZone, Utc};

    #[test]
    fn test_client_rtc_signal_roundtrip() {
        let raw = r#"{"id":1,"a":7,"t":"5","p":{"ev":"rtc_offer","d":{"stream_id":"r1__7__browser","target_user_id":9,"sdp":"v=0"}}}"#;
        let sig: Signal = serde_json::from_str(raw).unwrap();
        assert!(matches!(sig.payload(), Payload::RtcClient(ClientRtcSignal::RtcOffer(_))));

        let reserialized = serde_json::to_string(&sig).unwrap();
        let reparsed: Signal = serde_json::from_str(&reserialized).unwrap();
        assert!(matches!(reparsed.payload(), Payload::RtcClient(ClientRtcSignal::RtcOffer(_))));
    }

    #[test]
    fn test_all_client_rtc_signal_variants_roundtrip() {
        let cases = [
            r#"{"id":1,"a":2,"t":"5","p":{"ev":"rtc_viewer_ready","d":{"stream_id":"r1__1__browser"}}}"#,
            r#"{"id":2,"a":1,"t":"5","p":{"ev":"rtc_offer","d":{"stream_id":"r1__1__browser","target_user_id":2,"sdp":"offer-sdp"}}}"#,
            r#"{"id":3,"a":2,"t":"5","p":{"ev":"rtc_answer","d":{"stream_id":"r1__1__browser","target_user_id":1,"sdp":"answer-sdp"}}}"#,
            r#"{"id":4,"a":1,"t":"5","p":{"ev":"rtc_ice","d":{"stream_id":"r1__1__browser","target_user_id":2,"candidate":{"candidate":"cand:1","sdpMid":"0","sdpMLineIndex":0}}}}"#,
            r#"{"id":5,"a":2,"t":"5","p":{"ev":"rtc_p2p_failed","d":{"stream_id":"r1__1__browser","reason":"timeout"}}}"#,
        ];

        for raw in cases {
            let sig: Signal = serde_json::from_str(raw).unwrap();
            let encoded = serde_json::to_string(&sig).unwrap();
            let decoded: Signal = serde_json::from_str(&encoded).unwrap();
            assert!(matches!(decoded.payload(), Payload::RtcClient(_)));
        }
    }

    #[test]
    fn test_all_server_media_rtc_events_serialize_wire_format() {
        let ts = Utc.with_ymd_and_hms(2026, 12, 18, 10, 0, 0).unwrap();
        let events = vec![
            Event::stream_started(
                "r1__1__browser".into(),
                1,
                StreamSource::Browser,
                TransportMode::P2p,
                ts,
            ),
            Event::stream_mode_changed(
                "r1__1__browser".into(),
                TransportMode::Sfu,
                "threshold".into(),
            ),
            Event::stream_ended("r1__1__browser".into(), "host_left".into()),
            Event::room_cover_updated(Some("/room/r1/cover?v=abc".into())),
            Event::room_cover_updated(None),
            Event::rtc_prepare_sfu(
                "r1__1__browser".into(),
                "threshold".into(),
                "/rtc/whip/r1".into(),
            ),
            Event::rtc_peer_join("r1__1__browser".into(), 2),
            Event::rtc_peer_leave("r1__1__browser".into(), 2),
            Event::rtc_offer("r1__1__browser".into(), 1, 2, "v=0".into()),
            Event::rtc_answer("r1__1__browser".into(), 2, 1, "v=0".into()),
            Event::rtc_ice(
                "r1__1__browser".into(),
                1,
                2,
                serde_json::json!({"candidate": "cand:1", "sdpMid": "0"}),
            ),
            Event::rtc_force_stop("r1__1__browser".into(), "host_transferred".into()),
        ];

        for ev in events {
            let sig = Signal::event(1, -1, ev);
            let json = serde_json::to_value(&sig).unwrap();
            assert_eq!(json["t"], "4");
            assert!(json["p"]["ev"].is_string());
            assert!(json["p"]["d"].is_object());
            let decoded: Signal = serde_json::from_value(json).unwrap();
            assert!(matches!(decoded.payload(), Payload::Event(_)));
        }
    }
}