use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response as AxumResponse};
use serde::Serialize;

use crate::model::chat::Event as ChatEvent;
use crate::service::media::RoomCover;
use crate::service::room::RoomError;

use super::{AppState, Jwt, Response};

#[derive(Serialize)]
struct CoverResp {
    cover_url: Option<String>,
}

/// Sniff supported image formats strictly from magic bytes (never trusting client `Content-Type`).
pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        Some("image/jpeg")
    } else if bytes.len() >= 8 && bytes[0..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        Some("image/png")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let trimmed = if_none_match.trim();
    if trimmed == "*" {
        return true;
    }
    trimmed.split(',').any(|part| {
        let tag = part.trim();
        let tag = tag.strip_prefix("W/").unwrap_or(tag);
        let unquoted = tag
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(tag);
        unquoted == etag
    })
}

fn cover_cache_headers(etag: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{etag}\"")).unwrap(),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=60"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers
}

pub async fn get_cover(
    _jwt: Jwt,
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    req_headers: HeaderMap,
) -> AxumResponse {
    let Ok(room) = state.rooms.get_room_by_link(&room_id) else {
        return (StatusCode::NOT_FOUND, "Room not found").into_response();
    };
    let Some(cover) = room.cover() else {
        return (StatusCode::NOT_FOUND, "Cover not found").into_response();
    };

    let mut headers = cover_cache_headers(&cover.etag);
    if req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|val| etag_matches(val, &cover.etag))
    {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }

    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&cover.content_type).unwrap(),
    );
    (StatusCode::OK, headers, cover.bytes).into_response()
}

pub async fn put_cover(
    jwt: Jwt,
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    req: Request,
) -> AxumResponse {
    let Ok(room) = state.rooms.get_room_by_link(&room_id) else {
        return (StatusCode::NOT_FOUND, "Room not found").into_response();
    };
    if room.host_id() != jwt.sub {
        return (
            StatusCode::FORBIDDEN,
            "Only the host can update the room cover",
        )
            .into_response();
    }

    let body = match Bytes::from_request(req, &state).await {
        Ok(b) => b,
        Err(rejection) => return rejection.into_response(),
    };

    if body.len() > state.config.max_cover_bytes {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Cover image exceeds maximum allowed size",
        )
            .into_response();
    }

    let Some(mime) = detect_image_mime(&body) else {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Cover image must be JPEG, PNG, or WebP",
        )
            .into_response();
    };

    let cover = RoomCover::new(body, mime);
    let cover_url = format!("/room/{}/cover?v={}", room.share_link(), cover.etag);
    let committed_room = match state.rooms.set_cover_if_host(&room_id, jwt.sub, cover) {
        Ok(r) => r,
        Err(RoomError::RoomNotFound) => {
            return (StatusCode::NOT_FOUND, "Room not found").into_response();
        }
        Err(_) => {
            return (
                StatusCode::FORBIDDEN,
                "Only the host can update the room cover",
            )
                .into_response();
        }
    };

    if let Err(e) = committed_room
        .sync_event(jwt.sub, ChatEvent::room_cover_updated(Some(cover_url.clone())))
        .await
    {
        eprintln!("Failed to broadcast room cover update event: {e}");
    }

    Response::success(Some(CoverResp {
        cover_url: Some(cover_url),
    }))
    .into_response()
}

pub async fn delete_cover(
    jwt: Jwt,
    State(state): State<AppState>,
    Path(room_id): Path<String>,
) -> AxumResponse {
    let room = match state.rooms.clear_cover_if_host(&room_id, jwt.sub) {
        Ok(r) => r,
        Err(RoomError::RoomNotFound) => {
            return (StatusCode::NOT_FOUND, "Room not found").into_response();
        }
        Err(_) => {
            return (
                StatusCode::FORBIDDEN,
                "Only the host can delete the room cover",
            )
                .into_response();
        }
    };
    if let Err(e) = room
        .sync_event(jwt.sub, ChatEvent::room_cover_updated(None))
        .await
    {
        eprintln!("Failed to broadcast room cover clear event: {e}");
    }

    Response::success(Some(CoverResp { cover_url: None })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_image_mime_magic_bytes() {
        assert_eq!(detect_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(
            detect_image_mime(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]),
            Some("image/png")
        );
        assert_eq!(detect_image_mime(b"RIFF\x00\x00\x00\x00WEBP"), Some("image/webp"));
        assert_eq!(detect_image_mime(b"<svg></svg>"), None);
        assert_eq!(detect_image_mime(b"GIF89a"), None);
        assert_eq!(detect_image_mime(b""), None);
    }

    #[test]
    fn test_etag_matches_quoted_unquoted_and_weak() {
        assert!(etag_matches("\"abc123\"", "abc123"));
        assert!(etag_matches("abc123", "abc123"));
        assert!(etag_matches("W/\"abc123\"", "abc123"));
        assert!(etag_matches("\"other\", \"abc123\"", "abc123"));
        assert!(etag_matches("*", "abc123"));
        assert!(!etag_matches("\"different\"", "abc123"));
    }
}
