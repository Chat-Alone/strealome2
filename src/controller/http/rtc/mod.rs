use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response as AxumResponse};
use axum::routing::{patch, post};
use axum_extra::headers::{Cookie, HeaderMapExt};
use serde::Deserialize;

use crate::controller::{AppState, Jwt, JwtDomain, ObsPublishClaims};
use crate::service::media::{MediaError, StreamSource, UpstreamResponse};
use crate::service::room::RoomError;

#[derive(Debug, Deserialize)]
struct WhepQuery {
    stream_id: Option<String>,
}

/// Mount RFC 9725 WHIP/WHEP signaling proxy routes under `path`.
pub fn route(path: &str) -> Router<AppState> {
    let inner = Router::new()
        .route("/whip/{room}", post(whip))
        .route("/whep/{room}", post(whep))
        .route(
            "/session/{proxy_id}",
            patch(patch_session).delete(delete_session),
        );

    if path == "/" {
        inner
    } else {
        Router::new().nest(path, inner)
    }
}

fn parse_bearer_obs_claims(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<Option<ObsPublishClaims>, StatusCode> {
    let mut auth_headers = headers.get_all(header::AUTHORIZATION).iter();
    let Some(raw_auth) = auth_headers.next() else {
        return Ok(None);
    };
    if auth_headers.next().is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let auth_str = raw_auth.to_str().map_err(|_| StatusCode::UNAUTHORIZED)?;
    let (scheme, raw_token) = auth_str.split_once(' ').ok_or(StatusCode::UNAUTHORIZED)?;
    let token = raw_token.trim();
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let claims =
        ObsPublishClaims::decode(token, &state.jwt_secret).map_err(|_| StatusCode::UNAUTHORIZED)?;
    if claims.dom != JwtDomain::WebSocketStream || chrono::Utc::now().timestamp() >= claims.exp {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(Some(claims))
}

fn extract_bearer_obs(
    headers: &HeaderMap,
    state: &AppState,
    room_link: &str,
) -> Result<Option<(i32, u64)>, StatusCode> {
    let Some(claims) = parse_bearer_obs_claims(headers, state)? else {
        return Ok(None);
    };

    let room = state
        .rooms
        .get_room_by_link(room_link)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if claims.room != room_link || claims.sub != room.host_id() {
        return Err(StatusCode::FORBIDDEN);
    }
    if claims.ver != room.obs_token_version()
        || !claims.verify_for_room(room_link, room.host_id(), room.obs_token_version())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }

    Ok(Some((claims.sub, claims.ver)))
}

fn ensure_authenticated_session_caller(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<(), StatusCode> {
    if parse_bearer_obs_claims(headers, state)?.is_some() {
        return Ok(());
    }
    let _ = extract_cookie_jwt(headers, state)?;
    Ok(())
}

fn extract_cookie_jwt(headers: &HeaderMap, state: &AppState) -> Result<Jwt, StatusCode> {
    let token = headers
        .typed_get::<Cookie>()
        .and_then(|c| c.get("token").map(str::to_string))
        .ok_or(StatusCode::UNAUTHORIZED)?;

    let jwt = Jwt::decode(&token, &state.jwt_secret).map_err(|_| StatusCode::UNAUTHORIZED)?;
    if !jwt.verify(JwtDomain::Http) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(jwt)
}

fn extract_whip_caller(
    headers: &HeaderMap,
    state: &AppState,
    room_link: &str,
) -> Result<(i32, StreamSource, Option<u64>), StatusCode> {
    if let Some((user_id, ver)) = extract_bearer_obs(headers, state, room_link)? {
        return Ok((user_id, StreamSource::Obs, Some(ver)));
    }

    let jwt = extract_cookie_jwt(headers, state)?;
    let room = state
        .rooms
        .get_room_by_link(room_link)
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if room.host_id() != jwt.sub {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok((jwt.sub, StreamSource::Browser, None))
}

fn extract_session_caller(
    headers: &HeaderMap,
    state: &AppState,
    room_link: &str,
) -> Result<(i32, Option<u64>), StatusCode> {
    if let Some((user_id, ver)) = extract_bearer_obs(headers, state, room_link)? {
        return Ok((user_id, Some(ver)));
    }

    let jwt = extract_cookie_jwt(headers, state)?;
    Ok((jwt.sub, None))
}

fn extract_header_str<'a>(
    headers: &'a HeaderMap,
    name: &HeaderName,
) -> Result<Option<&'a str>, StatusCode> {
    match headers.get(name) {
        Some(val) => val.to_str().map(Some).map_err(|_| StatusCode::BAD_REQUEST),
        None => Ok(None),
    }
}

fn upstream_to_axum_response(upstream: UpstreamResponse) -> AxumResponse {
    let status =
        StatusCode::from_u16(upstream.status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response_headers = HeaderMap::new();
    for (name, value) in upstream.headers {
        let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let Ok(header_value) = HeaderValue::from_str(&value) else {
            continue;
        };
        response_headers.append(header_name, header_value);
    }
    (status, response_headers, upstream.body).into_response()
}

fn media_error_to_response(err: MediaError) -> AxumResponse {
    let status = match &err {
        MediaError::Room(RoomError::RoomNotFound) | MediaError::NotFound(_) => {
            StatusCode::NOT_FOUND
        }
        MediaError::Room(RoomError::UserNotInRoom) | MediaError::Forbidden(_) => {
            StatusCode::FORBIDDEN
        }
        MediaError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
        MediaError::BadRequest(_) | MediaError::Room(_) => StatusCode::BAD_REQUEST,
        MediaError::Upstream(_) => StatusCode::BAD_GATEWAY,
        MediaError::UpstreamStatus(code, _) => match code.as_u16() {
            400 | 404 | 409 | 412 | 415 => {
                StatusCode::from_u16(code.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            _ => StatusCode::BAD_GATEWAY,
        },
    };
    (status, err.to_string()).into_response()
}

async fn whip(
    State(state): State<AppState>,
    Path(room_link): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let (host_id, source, obs_token_ver) =
        match extract_whip_caller(&headers, &state, &room_link) {
            Ok(caller) => caller,
            Err(status) => return status.into_response(),
        };

    let content_type = match extract_header_str(&headers, &header::CONTENT_TYPE) {
        Ok(Some(ct)) if !ct.trim().is_empty() => ct,
        Ok(_) => "application/sdp",
        Err(status) => return status.into_response(),
    };

    match state
        .media
        .proxy_whip(
            &room_link,
            host_id,
            source,
            obs_token_ver,
            body,
            content_type,
        )
        .await
    {
        Ok(resp) => upstream_to_axum_response(resp),
        Err(err) => media_error_to_response(err),
    }
}

async fn whep(
    jwt: Jwt,
    State(state): State<AppState>,
    Path(room_link): Path<String>,
    Query(query): Query<WhepQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let content_type = match extract_header_str(&headers, &header::CONTENT_TYPE) {
        Ok(Some(ct)) if !ct.trim().is_empty() => ct,
        Ok(_) => "application/sdp",
        Err(status) => return status.into_response(),
    };

    match state
        .media
        .proxy_whep(
            &room_link,
            jwt.sub,
            query.stream_id.as_deref(),
            body,
            content_type,
        )
        .await
    {
        Ok(resp) => upstream_to_axum_response(resp),
        Err(err) => media_error_to_response(err),
    }
}

async fn patch_session(
    State(state): State<AppState>,
    Path(proxy_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AxumResponse {
    let Some(session) = state.media.lookup_proxy_session(&proxy_id) else {
        return match ensure_authenticated_session_caller(&headers, &state) {
            Ok(()) => StatusCode::NOT_FOUND.into_response(),
            Err(status) => status.into_response(),
        };
    };

    let (caller_id, obs_token_ver) =
        match extract_session_caller(&headers, &state, &session.room_link) {
            Ok(caller) => caller,
            Err(status) => return status.into_response(),
        };

    let content_type = match extract_header_str(&headers, &header::CONTENT_TYPE) {
        Ok(Some(ct)) if !ct.trim().is_empty() => ct,
        Ok(_) => "application/trickle-ice-sdpfrag",
        Err(status) => return status.into_response(),
    };
    let if_match = match extract_header_str(&headers, &header::IF_MATCH) {
        Ok(v) => v,
        Err(status) => return status.into_response(),
    };

    match state
        .media
        .proxy_session_patch(
            &proxy_id,
            caller_id,
            obs_token_ver,
            body,
            content_type,
            if_match,
        )
        .await
    {
        Ok(resp) => upstream_to_axum_response(resp),
        Err(err) => media_error_to_response(err),
    }
}

async fn delete_session(
    State(state): State<AppState>,
    Path(proxy_id): Path<String>,
    headers: HeaderMap,
) -> AxumResponse {
    let Some(session) = state.media.lookup_proxy_session(&proxy_id) else {
        return match ensure_authenticated_session_caller(&headers, &state) {
            Ok(()) => StatusCode::NOT_FOUND.into_response(),
            Err(status) => status.into_response(),
        };
    };

    let (caller_id, obs_token_ver) =
        match extract_session_caller(&headers, &state, &session.room_link) {
            Ok(caller) => caller,
            Err(status) => return status.into_response(),
        };

    match state
        .media
        .proxy_session_delete(&proxy_id, caller_id, obs_token_ver)
        .await
    {
        Ok(resp) => upstream_to_axum_response(resp),
        Err(err) => media_error_to_response(err),
    }
}
