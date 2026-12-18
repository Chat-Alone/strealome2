use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use strealome::config::AppConfig;
use strealome::controller::{AppState, JwtAuthMethod, JwtDomain, build_router};
use strealome::repository::{Repo, RepoConfig};
use strealome::service::media::MediaService;
use strealome::service::room::Rooms;
use tower::ServiceExt;

fn setup_asset_router() -> Router {
    let config = Arc::new(AppConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        jwt_secret: "frontend-assets-test-secret".to_string(),
        jwt_exp_mins: 300,
        jwt_long_exp_days: 7,
        db_path: ":memory:".to_string(),
        liveion_internal_url: "http://127.0.0.1:9".to_string(),
        liveion_secret: None,
        public_stun_urls: "stun:stun.cloudflare.com:3478".to_string(),
        room_release_secs: 15,
        max_cover_bytes: 524_288,
        obs_token_exp_hours: 24,
    });

    let repo_cfg = RepoConfig {
        url: Some(":memory:".to_string()),
        username: None,
        password: None,
        database: None,
        schema: Some("strealome".to_string()),
    };
    let repo: Arc<dyn strealome::repository::Repository> =
        Arc::new(Repo::open(&repo_cfg).expect("open in-memory sqlite repo"));

    let rooms = Rooms::with_release_duration(config.room_release_duration());
    let media = MediaService::new(config.clone(), rooms.clone());

    let http_state = AppState {
        config: config.clone(),
        repository: repo.clone(),
        rooms: rooms.clone(),
        media: media.clone(),
        jwt_auth_method: JwtAuthMethod::Cookie,
        jwt_secret: config.jwt_secret.clone(),
        jwt_exp_duration: config.jwt_exp_duration(),
        jwt_exp_dur_long: config.jwt_long_exp_duration(),
        jwt_domain: JwtDomain::Http,
    };

    let ws_state = AppState {
        config: config.clone(),
        repository: repo,
        rooms,
        media,
        jwt_auth_method: JwtAuthMethod::Query,
        jwt_secret: config.jwt_secret.clone(),
        jwt_exp_duration: config.jwt_exp_duration(),
        jwt_exp_dur_long: config.jwt_long_exp_duration(),
        jwt_domain: JwtDomain::WebSocketChat,
    };

    build_router(http_state, ws_state)
}

#[tokio::test]
async fn test_legacy_srs_sdk_removed_and_returns_404() {
    assert!(
        !Path::new("frontend/public/srs.sdk.js").exists(),
        "frontend/public/srs.sdk.js must be deleted"
    );

    let router = setup_asset_router();
    let res = router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/public/srs.sdk.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(
        res.status(),
        StatusCode::NOT_FOUND,
        "GET /public/srs.sdk.js must return 404 Not Found"
    );
}

#[tokio::test]
async fn test_core_es_modules_served_with_javascript_mime() {
    let router = setup_asset_router();
    let paths = [
        "/public/js/api.js",
        "/public/js/ws-client.js",
        "/public/js/chat.js",
        "/public/js/capture.js",
        "/public/js/whip-whep.js",
        "/public/js/p2p-manager.js",
        "/public/js/player.js",
        "/public/js/broadcast-panel.js",
        "/public/js/main.js",
    ];

    let mut disk_js_count = 0usize;
    for entry in std::fs::read_dir("frontend/public/js").expect("read frontend/public/js") {
        let entry = entry.expect("dir entry");
        if entry.path().extension().and_then(|e| e.to_str()) == Some("js") {
            disk_js_count += 1;
        }
    }
    assert_eq!(
        disk_js_count,
        paths.len(),
        "expected exactly {} ES modules in frontend/public/js",
        paths.len()
    );

    for path in paths {
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::OK, "GET {path} must return 200");
        let content_type = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.to_ascii_lowercase().contains("javascript"),
            "GET {path} Content-Type must contain javascript, got: {content_type}"
        );
    }
}

#[test]
fn test_stream_html_removes_srs_and_has_required_broadcast_dom_ids() {
    let html = std::fs::read_to_string("frontend/stream.html")
        .expect("read frontend/stream.html");

    assert!(
        html.contains(r#"<script type="module" src="/public/js/main.js">"#),
        "frontend/stream.html must load /public/js/main.js as an ES module"
    );
    assert!(
        !html.contains("srs.sdk.js"),
        "frontend/stream.html must not reference srs.sdk.js"
    );
    assert!(
        !html.contains("SrsRtcPlayerAsync"),
        "frontend/stream.html must not reference SrsRtcPlayerAsync"
    );
    assert!(
        !html.contains("/api/v1/streams/"),
        "frontend/stream.html must not reference /api/v1/streams/"
    );
    assert!(
        !html.to_ascii_lowercase().contains("jquery"),
        "frontend/stream.html must not load jQuery"
    );

    let required_ids = [
        "broadcastBtn",
        "stopLiveHeaderBtn",
        "broadcastModal",
        "liveStatusCapsule",
        "statsPopover",
        "hostLiveBar",
        "obsStageCard",
        "offlineCoverBackdrop",
        "offlineStartLiveBtn",
    ];

    for id in required_ids {
        let needle = format!(r#"id="{id}""#);
        assert!(
            html.contains(&needle),
            "frontend/stream.html must contain element with {needle}"
        );
    }
}

fn strip_js_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' || bytes[i] == b'`' {
            let quote = bytes[i];
            out.push(quote as char);
            i += 1;
            while i < bytes.len() {
                let ch = src[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if ch == '\\' && i < bytes.len() {
                    let esc = src[i..].chars().next().unwrap();
                    out.push(esc);
                    i += esc.len_utf8();
                } else if ch as u32 == quote as u32 {
                    break;
                }
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn collect_exported_symbols(src: &str) -> HashSet<String> {
    let mut exports = HashSet::new();
    for line in src.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("export ") {
            if let Some(rest) = rest.strip_prefix("async function ") {
                if let Some(name) = rest.split(|c: char| !c.is_alphanumeric() && c != '_').next() {
                    exports.insert(name.to_string());
                }
            } else if let Some(rest) = rest.strip_prefix("function ") {
                if let Some(name) = rest.split(|c: char| !c.is_alphanumeric() && c != '_').next() {
                    exports.insert(name.to_string());
                }
            } else if let Some(rest) = rest.strip_prefix("class ") {
                if let Some(name) = rest.split(|c: char| !c.is_alphanumeric() && c != '_').next() {
                    exports.insert(name.to_string());
                }
            } else if let Some(rest) = rest
                .strip_prefix("const ")
                .or_else(|| rest.strip_prefix("let "))
                .or_else(|| rest.strip_prefix("var "))
            {
                if let Some(name) = rest.split(|c: char| !c.is_alphanumeric() && c != '_').next() {
                    exports.insert(name.to_string());
                }
            } else if let Some(rest) = rest.strip_prefix("default ") {
                let _ = rest;
                exports.insert("default".to_string());
            } else if rest.starts_with('{') {
                if let Some(end) = rest.find('}') {
                    for part in rest[1..end].split(',') {
                        let name = part
                            .split(" as ")
                            .last()
                            .unwrap_or("")
                            .trim();
                        if !name.is_empty() {
                            exports.insert(name.to_string());
                        }
                    }
                }
            }
        }
    }
    exports
}

#[test]
fn test_es_module_imports_and_exports_integrity() {
    let js_dir = Path::new("frontend/public/js");
    assert!(js_dir.is_dir(), "frontend/public/js directory must exist");

    let mut file_contents: HashMap<String, String> = HashMap::new();
    let mut file_exports: HashMap<String, HashSet<String>> = HashMap::new();

    for entry in std::fs::read_dir(js_dir).expect("read frontend/public/js") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("js") {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let content = std::fs::read_to_string(&path).expect("read js file");
            assert!(
                !content.contains("srs.sdk.js"),
                "{name} must not reference srs.sdk.js"
            );
            assert!(
                !content.contains("/api/v1/streams/"),
                "{name} must not reference /api/v1/streams/"
            );
            assert!(
                !content.contains("jQuery") && !content.contains("$("),
                "{name} must not depend on jQuery"
            );
            file_exports.insert(name.clone(), collect_exported_symbols(&content));
            file_contents.insert(name, content);
        }
    }

    let expected_api_exports = [
        "getRoomIdFromUrl",
        "fetchProfile",
        "fetchRoomDetail",
        "fetchWsToken",
        "fetchUserDetails",
        "fetchViewersList",
        "sendChatMessage",
        "updateRoomName",
        "transferHost",
        "uploadRoomCover",
        "deleteRoomCover",
        "fetchObsCredentials",
        "resetObsCredentials",
        "startBrowserStream",
        "updateStreamPreference",
        "stopStream",
        "logout",
    ];
    let api_exports = file_exports
        .get("api.js")
        .expect("frontend/public/js/api.js must exist");
    for sym in expected_api_exports {
        assert!(
            api_exports.contains(sym),
            "api.js must export {sym}"
        );
    }

    let ws_exports = file_exports
        .get("ws-client.js")
        .expect("frontend/public/js/ws-client.js must exist");
    assert!(
        ws_exports.contains("RoomWsClient"),
        "ws-client.js must export RoomWsClient"
    );

    let chat_exports = file_exports
        .get("chat.js")
        .expect("frontend/public/js/chat.js must exist");
    for sym in [
        "initChatUI",
        "showToast",
        "showSuccessToast",
        "showWarningToast",
        "showErrorToast",
        "formatTime",
    ] {
        assert!(
            chat_exports.contains(sym),
            "chat.js must export {sym}"
        );
    }

    let capture_exports = file_exports
        .get("capture.js")
        .expect("frontend/public/js/capture.js must exist");
    for sym in [
        "MediaCaptureManager",
        "compressImageFile",
        "captureCoverBlob",
    ] {
        assert!(
            capture_exports.contains(sym),
            "capture.js must export {sym}"
        );
    }

    let whip_whep_exports = file_exports
        .get("whip-whep.js")
        .expect("frontend/public/js/whip-whep.js must exist");
    for sym in [
        "getSupportedVideoCodecs",
        "applyVideoSenderParameters",
        "applyCodecPreference",
        "extractRtcStats",
        "WhipPublisher",
        "WhepPlayer",
    ] {
        assert!(
            whip_whep_exports.contains(sym),
            "whip-whep.js must export {sym}"
        );
    }

    let p2p_exports = file_exports
        .get("p2p-manager.js")
        .expect("frontend/public/js/p2p-manager.js must exist");
    for sym in ["P2pHostManager", "P2pViewerManager"] {
        assert!(
            p2p_exports.contains(sym),
            "p2p-manager.js must export {sym}"
        );
    }

    let player_exports = file_exports
        .get("player.js")
        .expect("frontend/public/js/player.js must exist");
    assert!(
        player_exports.contains("StagePlayer"),
        "player.js must export StagePlayer"
    );

    let panel_exports = file_exports
        .get("broadcast-panel.js")
        .expect("frontend/public/js/broadcast-panel.js must exist");
    assert!(
        panel_exports.contains("BroadcastPanel"),
        "broadcast-panel.js must export BroadcastPanel"
    );

    // Verify all relative ES module imports resolve to real files and exported symbols
    for (file_name, content) in &file_contents {
        let stripped = strip_js_comments(content);
        let joined = stripped.replace('\n', " ");
        for stmt in joined.split(';') {
            let s = stmt.trim();
            if !s.starts_with("import ") {
                continue;
            }
            if let Some(from_idx) = s.find(" from ") {
                let spec_part = s["import ".len()..from_idx].trim();
                let target_raw = s[from_idx + " from ".len()..].trim();
                let target = target_raw.trim_matches(|c| c == '\'' || c == '"');
                let target_file = target.strip_prefix("./").unwrap_or(target);
                assert!(
                    target.starts_with("./") && file_exports.contains_key(target_file),
                    "{file_name}: import target '{target}' does not resolve to a local module in frontend/public/js/"
                );

                if let (Some(open), Some(close)) = (spec_part.find('{'), spec_part.find('}')) {
                    let target_exports = &file_exports[target_file];
                    for raw_sym in spec_part[open + 1..close].split(',') {
                        let orig = raw_sym
                            .split(" as ")
                            .next()
                            .unwrap_or("")
                            .trim();
                        if !orig.is_empty() {
                            assert!(
                                target_exports.contains(orig),
                                "{file_name}: '{orig}' is not exported by {target_file}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn test_main_js_clears_loading_overlay_on_ws_failure() {
    let main_js = std::fs::read_to_string("frontend/public/js/main.js")
        .expect("read frontend/public/js/main.js");

    let ws_close_idx = main_js
        .find("ws.on('close'")
        .expect("main.js must register ws.on('close')");
    let ws_error_idx = main_js
        .find("ws.on('error'")
        .expect("main.js must register ws.on('error')");
    let close_block = &main_js[ws_close_idx..ws_error_idx];

    let after_error = &main_js[ws_error_idx..];
    let error_end = after_error.find("});").unwrap_or(after_error.len());
    let error_block = &after_error[..error_end];

    assert!(
        close_block.contains("hideLoadingOverlay") || close_block.contains("loadingContainer.style.display"),
        "ws.on('close') must hide #loadingContainer so initial WS failure does not trap the UI"
    );
    assert!(
        error_block.contains("hideLoadingOverlay") || error_block.contains("loadingContainer.style.display"),
        "ws.on('error') must hide #loadingContainer so initial WS errors do not trap the UI"
    );
}

#[test]
fn test_capture_and_whip_whep_module_contracts() {
    let capture_js = std::fs::read_to_string("frontend/public/js/capture.js")
        .expect("read frontend/public/js/capture.js");
    for required in [
        "getDisplayMedia",
        "getUserMedia",
        "createMediaStreamDestination",
        "contentHint",
        "stopPreviewOnly",
        "stopAll",
    ] {
        assert!(
            capture_js.contains(required),
            "capture.js must reference {required}"
        );
    }

    let whip_whep_js = std::fs::read_to_string("frontend/public/js/whip-whep.js")
        .expect("read frontend/public/js/whip-whep.js");
    for required in [
        "application/sdp",
        "application/trickle-ice-sdpfrag",
        "If-Match",
        "same-origin",
        "keepalive",
        "setCodecPreferences",
        "setParameters",
        "degradationPreference",
        "9 RTP/AVP 0",
    ] {
        assert!(
            whip_whep_js.contains(required),
            "whip-whep.js must reference {required}"
        );
    }

    let frag_idx = whip_whep_js
        .find("function formatTrickleIceSdpFrags")
        .expect("formatTrickleIceSdpFrags must exist");
    let frag_fn = &whip_whep_js[frag_idx..];
    let m_line_pos = frag_fn
        .find("9 RTP/AVP 0")
        .expect("formatTrickleIceSdpFrags must emit m=<media> 9 RTP/AVP 0");
    let mid_pos = frag_fn
        .find("a=mid:")
        .expect("formatTrickleIceSdpFrags must emit a=mid:");
    assert!(
        m_line_pos < mid_pos,
        "formatTrickleIceSdpFrags must emit m= pseudo-media-description before a=mid:"
    );

    let sender_fn_idx = whip_whep_js
        .find("export async function applyVideoSenderParameters")
        .expect("applyVideoSenderParameters must exist");
    let sender_fn = &whip_whep_js[sender_fn_idx..];
    let catch_pos = sender_fn
        .find("} catch")
        .expect("applyVideoSenderParameters must have catch fallback");
    let after_catch = &sender_fn[catch_pos..];
    assert!(
        after_catch.contains("buildSenderParams") || after_catch.contains("getParameters"),
        "applyVideoSenderParameters fallback must re-fetch fresh sender parameters instead of reusing stale params"
    );

    let cam_fn_idx = capture_js
        .find("async startCameraPreview(")
        .expect("startCameraPreview must exist");
    let cam_fn = &capture_js[cam_fn_idx..];
    let stop_pos = cam_fn
        .find("this._releaseCurrentPreviewVideo()")
        .or_else(|| cam_fn.find("this.stopPreviewVideo()"))
        .expect("startCameraPreview must release existing camera preview");
    let gum_pos = cam_fn
        .find("getUserMediaWithDeviceFallback")
        .expect("startCameraPreview must acquire camera via getUserMediaWithDeviceFallback");
    assert!(
        stop_pos < gum_pos,
        "startCameraPreview must release active camera preview before re-acquiring"
    );
    assert!(
        cam_fn.contains("opGen !== this._previewVideoOpGen"),
        "startCameraPreview must check preview generation before replacing shared capture state"
    );
    assert!(
        capture_js.contains("NotReadableError"),
        "capture.js must handle NotReadableError on single-handle camera drivers"
    );
}

fn collect_html_ids(html: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    for quote in ['"', '\''] {
        let pattern = format!("id={quote}");
        let mut search_from = 0;
        while let Some(rel_idx) = html[search_from..].find(&pattern) {
            let start = search_from + rel_idx + pattern.len();
            if let Some(end_rel) = html[start..].find(quote) {
                let id = html[start..start + end_rel].trim();
                if !id.is_empty() {
                    ids.insert(id.to_string());
                }
                search_from = start + end_rel + 1;
            } else {
                break;
            }
        }
    }
    ids
}

fn collect_get_element_by_id_calls(js_src: &str) -> Vec<String> {
    let stripped = strip_js_comments(js_src);
    let mut ids = Vec::new();
    let needle = "getElementById";
    let mut search_from = 0;
    while let Some(rel_idx) = stripped[search_from..].find(needle) {
        let after_name = search_from + rel_idx + needle.len();
        let rest = stripped[after_name..].trim_start();
        if let Some(after_paren) = rest.strip_prefix('(') {
            let arg = after_paren.trim_start();
            if let Some(quote) = arg.chars().next().filter(|&c| c == '\'' || c == '"') {
                let after_quote = &arg[quote.len_utf8()..];
                if let Some(end_idx) = after_quote.find(quote) {
                    let id = &after_quote[..end_idx];
                    let after_id = after_quote[end_idx + quote.len_utf8()..].trim_start();
                    if after_id.starts_with(')') && !id.is_empty() {
                        ids.push(id.to_string());
                    }
                }
            }
        }
        search_from = after_name;
    }
    ids
}

#[test]
fn test_dom_ids_referenced_by_js_exist_in_stream_html() {
    let html = std::fs::read_to_string("frontend/stream.html")
        .expect("read frontend/stream.html");
    let html_ids = collect_html_ids(&html);
    let dynamic_ids: HashSet<&str> = ["streamVideo"].into_iter().collect();

    let js_dir = Path::new("frontend/public/js");
    for entry in std::fs::read_dir(js_dir).expect("read frontend/public/js") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("js") {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let content = std::fs::read_to_string(&path).expect("read js file");
            for id in collect_get_element_by_id_calls(&content) {
                assert!(
                    html_ids.contains(&id) || dynamic_ids.contains(id.as_str()),
                    "{name}: getElementById('{id}') does not exist in frontend/stream.html"
                );
            }
        }
    }
}

#[test]
fn test_p2p_player_broadcast_module_contracts() {
    let p2p_js = std::fs::read_to_string("frontend/public/js/p2p-manager.js")
        .expect("read frontend/public/js/p2p-manager.js");
    for required in [
        "rtc_viewer_ready",
        "rtc_offer",
        "rtc_answer",
        "rtc_ice",
        "rtc_p2p_failed",
        "closeAllWithGrace",
        "replaceVideoTrack",
        "setMaxBitrate",
        "extractRtcStats",
        "remoteDescription",
    ] {
        assert!(
            p2p_js.contains(required),
            "p2p-manager.js must reference {required}"
        );
    }

    let player_js = std::fs::read_to_string("frontend/public/js/player.js")
        .expect("read frontend/public/js/player.js");
    for required in [
        "setOffline",
        "setBrowserHostPreview",
        "setObsHostStage",
        "attachRemoteStream",
        "updateStatsBadge",
        "setCover",
        "streamVideo",
    ] {
        assert!(
            player_js.contains(required),
            "player.js must reference {required}"
        );
    }

    let panel_js = std::fs::read_to_string("frontend/public/js/broadcast-panel.js")
        .expect("read frontend/public/js/broadcast-panel.js");
    for required in [
        "strealome_broadcast_prefs_v1",
        "getSupportedVideoCodecs",
        "stopPreviewOnly",
        "compressImageFile",
        "captureCoverBlob",
        "paste",
        "_previewSessionGen",
        "_isPreviewSessionValid",
        "_releaseStalePreview",
    ] {
        assert!(
            panel_js.contains(required),
            "broadcast-panel.js must reference {required}"
        );
    }
    assert!(
        !panel_js.contains("this.prefs.source === 'camera' ? 'screen' : 'screen'"),
        "broadcast-panel.js must not have a dead identical-branch ternary in liveSwitchSourceBtn"
    );

    let main_js = std::fs::read_to_string("frontend/public/js/main.js")
        .expect("read frontend/public/js/main.js");
    for required in [
        "rtc_prepare_sfu",
        "rtc_peer_join",
        "rtc_peer_leave",
        "rtc_offer",
        "rtc_answer",
        "rtc_ice",
        "rtc_force_stop",
        "stream_mode_changed",
        "pagehide",
    ] {
        assert!(
            main_js.contains(required),
            "main.js must handle {required}"
        );
    }

    let ss_idx = main_js
        .find("ws.on('stream_started'")
        .expect("main.js must register ws.on('stream_started')");
    let ss_end = main_js[ss_idx..]
        .find("activateStageForStream")
        .expect("stream_started must dispatch activateStageForStream for non-self streams");
    let ss_guard_block = &main_js[ss_idx..ss_idx + ss_end];
    assert!(
        ss_guard_block.contains("state.isBrowserBroadcasting")
            && ss_guard_block.contains("state.startingBrowserStream"),
        "ws.on('stream_started') must guard on both isBrowserBroadcasting and startingBrowserStream"
    );
}

#[test]
fn test_index_html_room_cards_contract() {
    let html = std::fs::read_to_string("frontend/index.html")
        .expect("read frontend/index.html");

    assert!(
        html.contains("apiRoom.is_live"),
        "frontend/index.html must reference apiRoom.is_live"
    );
    assert!(
        html.contains("apiRoom.cover_url"),
        "frontend/index.html must reference apiRoom.cover_url"
    );
    assert!(
        !html.contains("apiRoom.hosting ? 'live' : 'offline'"),
        "frontend/index.html must no longer use apiRoom.hosting ? 'live' : 'offline'"
    );
    assert!(
        html.contains("escapeHtml"),
        "frontend/index.html must escape room fields with escapeHtml"
    );
    assert!(
        html.contains("进入房间"),
        "frontend/index.html must render 进入房间 button"
    );
    assert!(
        html.contains("未开播") && html.contains("直播中"),
        "frontend/index.html must display 直播中 and 未开播 badges"
    );
}

#[test]
fn test_frontend_race_guards_and_input_validation_contracts() {
    let api_js = std::fs::read_to_string("frontend/public/js/api.js").expect("read api.js");
    assert!(
        api_js.contains("Number.isInteger(numericId)") && api_js.contains("userId === null"),
        "api.js fetchUserDetails must reject null/empty/non-integer userId"
    );

    let chat_js = std::fs::read_to_string("frontend/public/js/chat.js").expect("read chat.js");
    assert!(
        chat_js.contains("!ws?.isConnected()"),
        "chat.js handleTransferOwnership must defer host mutation to ws.on('transfer') when connected"
    );

    let player_js = std::fs::read_to_string("frontend/public/js/player.js").expect("read player.js");
    let obs_layout_idx = player_js
        .find("_applyObsCardLayout(previewing)")
        .expect("_applyObsCardLayout must exist");
    let obs_layout_fn = &player_js[obs_layout_idx..];
    let remove_pos = obs_layout_fn.find("classList.remove(").unwrap();
    let else_pos = obs_layout_fn.find("} else {").unwrap();
    assert!(
        obs_layout_fn[remove_pos..else_pos].contains("'z-[6]'"),
        "player.js _applyObsCardLayout(true) must remove 'z-[6]' when switching to z-20"
    );

    let whip_whep_js =
        std::fs::read_to_string("frontend/public/js/whip-whep.js").expect("read whip-whep.js");
    let srd_pos = whip_whep_js
        .find("setRemoteDescription(")
        .expect("setRemoteDescription must exist");
    let after_srd = &whip_whep_js[srd_pos..];
    let flush_pos = after_srd
        .find("_flushTrickleQueue")
        .expect("_flushTrickleQueue must exist");
    assert!(
        after_srd[..flush_pos].contains("this.stopped")
            && after_srd[..flush_pos].contains("aborted: true"),
        "whip-whep.js must check stopped/closed state immediately after setRemoteDescription"
    );

    let capture_js =
        std::fs::read_to_string("frontend/public/js/capture.js").expect("read capture.js");
    assert!(
        capture_js.contains("deadStream.getAudioTracks()")
            && capture_js.contains("this.audioCtx?.state === 'running'"),
        "capture.js must stop sibling audio tracks on video end and require running AudioContext before using mixed output"
    );

    let panel_js = std::fs::read_to_string("frontend/public/js/broadcast-panel.js")
        .expect("read broadcast-panel.js");
    assert!(
        panel_js.contains("this.prefs.source === 'camera' && Boolean(this.prefs.mirrorPreview)")
            && panel_js.contains("if (this.activeTab !== 'browser')")
            && panel_js.contains("!this.isOpen() && !this.capture?.isBroadcasting"),
        "broadcast-panel.js must gate mirror-video on camera source and guard open() tab-switch races"
    );

    let main_js = std::fs::read_to_string("frontend/public/js/main.js").expect("read main.js");
    let on_host_idx = main_js.find("onHostChanged:").expect("onHostChanged must exist");
    let on_name_idx = main_js.find("onRoomNameChanged:").expect("onRoomNameChanged must exist");
    assert!(
        !main_js[on_host_idx..on_name_idx].contains("activateStageForStream"),
        "main.js onHostChanged must not pull WHEP on OBS host transfer"
    );
    assert!(
        main_js.contains("pendingPeerJoins.filter")
            && main_js.contains("!state.pendingPeerJoins.includes(data.viewer_id)"),
        "main.js must deduplicate pendingPeerJoins and prune on rtc_peer_leave"
    );
    assert!(
        main_js.contains("isHydratingRoom")
            && main_js.contains("pendingStreamEvents")
            && main_js.contains("reconcileHydratedStream")
            && main_js.contains("enqueueStreamLifecycle")
            && main_js.contains("pendingViewerP2p")
            && main_js.contains("sameStartedAt"),
        "main.js must serialize stream lifecycle events, guard make-before-break swaps, and reconcile during hydrateRoomState()"
    );
}
