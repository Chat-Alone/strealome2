# Strealome WebRTC & live777 Upgrade Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Upgrade Strealome from legacy external SRS/RTMP to a self-contained Rust `live777` (WHIP/WHEP) + hybrid Mode A (P2P-first with SFU fallback) platform featuring browser-native screen/camera broadcasting, pre-live preview with mic VU meter, live title & cover, revocable OBS WHIP credentials, `clap`+`dotenvy` CLI/env configuration, modular native ES Module frontend, and Docker+Caddy deployment.

**Architecture:** `live777` (`liveion`) binds HTTP exclusively to loopback (`127.0.0.1:7777`) while exposing WebRTC ICE UDP/TCP-mux publicly. Axum (`127.0.0.1:56657`, behind Caddy auto-TLS) serves as the single control plane: it authenticates room members and hosts, proxies RFC 9725 WHIP/WHEP SDP/PATCH/DELETE signaling to `liveion`, reconciles stream state via `liveion`'s `/api/sse/streams`, orchestrates Mode A P2P↔SFU Make-Before-Break transitions over the existing room WebSocket (extended with unicast and upstream RTC signaling), hosts ephemeral room covers in memory, and serves a refactored zero-build ES Module frontend.

**Tech Stack:** Rust 2024 Edition, Axum 0.8, Tokio 1.45, DashMap 7, `clap` 4 (`derive`, `env`), `dotenvy`, `reqwest` 0.12 (`rustls-tls`, `stream`), `uuid`, `bytes`, SQLite (`rusqlite`) / DuckDB (`duckdb`), `live777-server` (`liveion`), Caddy 2, Native Browser ES Modules + WebRTC + Web Audio API.

**Spec:** [docs/superpowers/specs/2026-12-18-strealome-webrtc-upgrade-design.md](file:///home/dev/strealome2/docs/superpowers/specs/2026-12-18-strealome-webrtc-upgrade-design.md)

## Global Constraints

- Rust 2024 Edition; keep existing `repo_sqlite` (default) and `repo_duckdb` Cargo features compiling cleanly.
- Zero frontend bundler/framework: native ES Modules under `frontend/public/js/`, served by existing `ServeDir`; no Node/npm/Vite/React/Vue.
- Preserve Stream Alone's existing dark/light CSS variable aesthetic (`--primary-bg`, `--secondary-bg`, `--border-color`, `--accent-color`) and all existing chat/viewer/emoji/theme/shortcut behaviors.
- Single active host stream per room in v1, but all room stream maps, `liveion` stream IDs (`{room_link}__{publisher_id}__{browser|obs}`), and WS RTC/stream payloads MUST key on `stream_id` to preserve future multi-stream upgradability.
- Never expose `liveion` HTTP port (`7777`) publicly; media traffic flows directly between clients and `liveion` (never proxied through Axum).
- All configuration parameters load via `dotenvy::dotenv().ok()` + `clap` (`CLI > ENV/.env > default`), with `JWT_SECRET` strictly required (non-blank).
- OBS streams MUST hold host ownership for the full duration of the active OBS stream even if the host refreshes/closes their browser tab; browser streams stop immediately when host WS disconnects.
- Browser hosts MUST bind local `MediaStream` to `<video muted>` (never pull own WHEP); OBS hosts default to a status/cover card with an explicit opt-in muted WHEP preview toggle.
- Delete `frontend/public/srs.sdk.js` and remove all `/api/v1/streams/` polling and legacy RTMP instructions.

## Review Focus

1. **Blank `JWT_SECRET` or missing `--db-path` parent directory** — Launching with whitespace-only `JWT_SECRET` must exit with a clear config error instead of signing tokens with blank keys; `--db-path` inside a non-existent directory must create parent folders automatically rather than panicking (pinned in Task 1).
2. **Stale `liveion` SSE snapshot right after `POST /rtc/whip/{room}`** — An SSE snapshot emitted within 3 seconds of a new WHIP session starting (before `liveion` reflects it) must NOT prematurely tear down the newly started stream, while a stream genuinely missing after >3s must be cleaned up (pinned in Task 3).
3. **Spoofed-MIME or oversized room cover upload** — Uploading non-image bytes (e.g., HTML/SVG) with `Content-Type: image/png` or payloads > `max_cover_bytes` (512 KB default) must be rejected via magic-byte inspection (`415`) and size limit (`413`), and served covers must include `X-Content-Type-Options: nosniff` (pinned in Task 4).
4. **Cross-room or revoked OBS Bearer Token replay** — A valid OBS token from Room A replayed on Room B's `/rtc/whip/{room_b}`, or a token used after `/obs-credentials/reset` or host transfer, must fail with `401`/`403` on `POST`, `PATCH`, and `DELETE` (pinned in Task 5).
5. **Spoofed `from_user_id` or cross-room/non-publisher WS RTC signaling** — A client sending `rtc_offer`/`rtc_ice` with a forged sender ID or targeting a user outside the room (or unrelated to the active stream's publisher) must have `from_user_id` forcibly overwritten from authenticated `jwt.sub` and unauthorized targets rejected/dropped (pinned in Task 6).

---

## File Structure

### Backend (`src/`)
- **Create `src/config.rs`** — `AppConfig` (`clap::Parser` + `dotenvy`), validation (`JWT_SECRET` non-blank), STUN URL parsing into `Vec<IceServerConfig>`.
- **Modify `src/repository/{config.rs,mod.rs,sqlite_impl.rs,duckdb_impl.rs}`** — Owned `String` fields in `RepoConfig`, `Repo::open(cfg: &RepoConfig)` removing compile-time `static REPO_CFG`, auto-create parent directory for DB file.
- **Create `src/model/chat/signal/event/media.rs`** — Wire structs for `StreamStarted`, `StreamModeChanged`, `StreamEnded`, `RoomCoverUpdated`, `RtcPrepareSfu`, `RtcPeerJoin`, `RtcPeerLeave`, `RtcOffer`, `RtcAnswer`, `RtcIce`, `RtcForceStop`, and client-to-server `ClientRtcSignal`.
- **Modify `src/model/chat/signal/{mod.rs,event/mod.rs}`** — Register new `Event` variants (`t: "4"`) and `Payload::RtcClient(ClientRtcSignal)` (`t: "5"`).
- **Create `src/service/media/{mod.rs,types.rs,client.rs,state_machine.rs,sse.rs}`** — Media domain types (`StreamSession`, `RoomCover`, `ProxySession`, `IceServerConfig`), `liveion` HTTP client + proxy session store, Mode A hybrid P2P↔SFU state machine (10s cutover guard, 15s SFU→P2P hysteresis), and `liveion` `/api/sse/streams` reconciler task.
- **Modify `src/service/room.rs`** — Add `streams`, `obs_token_version`, `cover`, `send_to_user`, configurable `release_duration`, OBS host-retention on `leave_room`, deferred host-transfer / empty-room checks on stream end, `change_host` bumping `obs_token_version` and returning active stream info.
- **Modify `src/service/chat.rs`** — Increase `MPSC_BUF_SIZE` to `256`, extract `handle_client_signal` for upstream `Payload::RtcClient` routing, notify `MediaService` on viewer join/leave and host WS disconnect.
- **Modify `src/controller/jwt.rs`** — Add `ObsPublishClaims` (`sub`, `room`, `ver`, `exp`, `iat`, `dom: JwtDomain::WebSocketStream`) encode/decode/verify helpers.
- **Modify `src/controller/mod.rs`** — Add `config: Arc<AppConfig>` and `media: MediaService` to `AppState`; expose `build_router(http_state, ws_state) -> Router` for integration testing.
- **Create `src/controller/http/room/{cover.rs,obs.rs,stream.rs}`** — Cover `GET`/`PUT`/`DELETE` (magic-byte check + `ETag` + `304`), OBS credentials `GET`/`POST reset`, browser stream lifecycle `POST start`/`PATCH preference`/`POST stop`.
- **Modify `src/controller/http/room/{mod.rs,response.rs,detail.rs,transfer.rs}`** — Fix `transfer.rs` host check (`403`) + stream teardown; extend `RoomResp` with `is_live`, `cover_url`, `streams`, and `/room/detail` with `ice_servers`.
- **Create `src/controller/http/rtc/mod.rs`** — Thin RFC 9725 WHIP/WHEP HTTP proxy (`/rtc/whip/{room}`, `/rtc/whep/{room}`, `/rtc/session/{proxy_id}` `PATCH`/`DELETE`).
- **Modify `src/controller/http/mod.rs`, `src/controller/ws/chat.rs`, `src/main.rs`** — Mount `/rtc` routes, wire `AppConfig`, `Repo::open`, `MediaService`, and `spawn_sse_sync`.

### Frontend (`frontend/`)
- **Delete `frontend/public/srs.sdk.js`** — Legacy SRS SDK removed.
- **Create `frontend/public/js/{api.js,ws-client.js,chat.js,capture.js,whip-whep.js,p2p-manager.js,player.js,broadcast-panel.js,main.js}`** — Native ES Modules split cleanly by responsibility.
- **Modify `frontend/stream.html`** — Strip inline JS and SRS polling, keep original Stream Alone CSS variables and layout, add Broadcast Panel modal, host live-control bar, status capsule & diagnostic popover, OBS-host stage card, and cover backdrop.
- **Modify `frontend/index.html`** — Render real `is_live` status, always enable「进入房间」button, and show 16:9 `cover_url` thumbnail header when set.

### Deployment & Tests
- **Modify `Dockerfile`, `.gitignore`** — Upgrade to `debian:bookworm-slim`, `EXPOSE 56657`, ignore `deploy/.env` and `deploy/data`.
- **Create `deploy/{docker-compose.yml,Caddyfile,live777.toml,.env.example}`** — Host-networked Caddy auto-TLS + Strealome + `live777` (loopback HTTP, public ICE UDP+TCP-mux, explicit `[[ice_servers]]`).
- **Create `tests/{media_http_api.rs,rtc_proxy.rs,frontend_assets.rs}`** — End-to-end Axum router, mock `liveion`, and static asset / ES Module integrity tests.

---

### Task 1: CLI/Env Config (`clap` + `dotenvy`) & Runtime-Configurable Repository

**Files:**
- Modify: `Cargo.toml`
- Create: `src/config.rs`
- Modify: `src/repository/config.rs:1-10`
- Modify: `src/repository/mod.rs:1-24`
- Modify: `src/repository/sqlite_impl.rs:1-72`
- Modify: `src/repository/duckdb_impl.rs:1-67`
- Modify: `src/main.rs:1-53`

**Interfaces:**
- Consumes: none (foundational task).
- Produces:
  - `crate::config::AppConfig` (`clap::Parser` + `AppConfig::load() -> Result<Self, String>`, `AppConfig::validate(&self) -> Result<(), String>`, `AppConfig::ice_servers(&self) -> Vec<IceServerConfig>`, `AppConfig::jwt_exp_duration(&self) -> chrono::Duration`, `AppConfig::jwt_long_exp_duration(&self) -> chrono::Duration`, `AppConfig::room_release_duration(&self) -> std::time::Duration`, `AppConfig::obs_token_exp_duration(&self) -> chrono::Duration`)
  - `crate::config::IceServerConfig { pub urls: Vec<String> }` (`Serialize`, `Deserialize`, `Clone`, `Debug`, `PartialEq`, `Eq`)
  - `crate::repository::RepoConfig { pub url: Option<String>, pub username: Option<String>, pub password: Option<String>, pub database: Option<String>, pub schema: Option<String> }`
  - `crate::repository::Repo::open(cfg: &RepoConfig) -> Result<Self, crate::repository::Error>`

- [ ] **Step 1: Add dependencies to `Cargo.toml`**

Add to `[dependencies]`:
- `clap = { version = "4", features = ["derive", "env"] }`
- `dotenvy = "0.15"`
- `reqwest = { version = "0.12", default-features = false, features = ["json", "stream", "rustls-tls"] }`
- `uuid = { version = "1", features = ["v4"] }`
- `bytes = "1"`

Add `[dev-dependencies]`:
- `tower = { version = "0.5", features = ["util"] }`
- `http-body-util = "0.1"`

- [ ] **Step 2: Write failing unit tests for `AppConfig` and `SqliteRepo::open`**

In `src/config.rs` (`#[cfg(test)] mod tests`):
```rust
#[test]
fn test_config_defaults_and_stun_parsing() {
    let cfg = AppConfig::try_parse_from(["strealome", "--jwt-secret", "super-secret"]).unwrap();
    assert!(cfg.validate().is_ok());
    assert_eq!(cfg.bind_addr, "127.0.0.1:56657");
    assert_eq!(cfg.jwt_exp_mins, 300);
    assert_eq!(cfg.jwt_long_exp_days, 7);
    assert_eq!(cfg.db_path, "res/sqlite.db");
    assert_eq!(cfg.liveion_internal_url, "http://127.0.0.1:7777");
    assert_eq!(cfg.room_release_secs, 15);
    assert_eq!(cfg.max_cover_bytes, 524_288);
    assert_eq!(cfg.obs_token_exp_hours, 24);
    assert_eq!(cfg.ice_servers().len(), 3);
}

#[test]
fn test_config_rejects_blank_jwt_secret() {
    let cfg = AppConfig::try_parse_from(["strealome", "--jwt-secret", "   "]).unwrap();
    assert!(cfg.validate().is_err());
}

#[test]
fn test_config_cli_flags_override_defaults() {
    let cfg = AppConfig::try_parse_from([
        "strealome",
        "--bind", "0.0.0.0:8080",
        "--jwt-secret", "k1",
        "--db-path", "/tmp/x.db",
        "--liveion-url", "http://127.0.0.1:9999",
        "--liveion-secret", "ls",
        "--stun-urls", "stun:a.example:3478, stun:b.example:3478",
        "--room-release-secs", "30",
        "--max-cover-bytes", "1024",
        "--obs-token-exp-hours", "12",
    ]).unwrap();
    assert!(cfg.validate().is_ok());
    assert_eq!(cfg.bind_addr, "0.0.0.0:8080");
    assert_eq!(cfg.liveion_secret.as_deref(), Some("ls"));
    assert_eq!(cfg.ice_servers()[0].urls, vec!["stun:a.example:3478"]);
    assert_eq!(cfg.ice_servers()[1].urls, vec!["stun:b.example:3478"]);
}
```
And in `src/repository/sqlite_impl.rs` (`#[cfg(test)] mod tests`):
```rust
#[test]
fn test_sqlite_open_creates_missing_parent_dir() {
    let dir = std::env::temp_dir().join(format!("strealome_test_{}", uuid::Uuid::new_v4()));
    let db_file = dir.join("nested").join("test.db");
    let cfg = RepoConfig {
        url: Some(db_file.to_string_lossy().into_owned()),
        username: None, password: None, database: None, schema: None,
    };
    let repo = SqliteRepo::open(&cfg);
    assert!(repo.is_ok());
    assert!(db_file.exists());
    let _ = std::fs::remove_dir_all(&dir);
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test config::tests sqlite_impl::tests`
Expected: FAIL (compile error — `config` module and `SqliteRepo::open` do not exist yet).

- [ ] **Step 4: Implement `src/config.rs`**

Define `#[derive(Parser, Clone, Debug)] pub struct AppConfig` with `#[command(name = "strealome")]` and fields mapping every spec flag/env var:
- `#[arg(long = "bind", env = "BIND_ADDR", default_value = "127.0.0.1:56657")] pub bind_addr: String`
- `#[arg(long = "jwt-secret", env = "JWT_SECRET")] pub jwt_secret: String`
- `#[arg(long = "jwt-exp-mins", env = "JWT_EXP_MINS", default_value_t = 300)] pub jwt_exp_mins: i64`
- `#[arg(long = "jwt-long-exp-days", env = "JWT_LONG_EXP_DAYS", default_value_t = 7)] pub jwt_long_exp_days: i64`
- `#[arg(long = "db-path", env = "DB_PATH", default_value = "res/sqlite.db")] pub db_path: String`
- `#[arg(long = "liveion-url", env = "LIVEION_INTERNAL_URL", default_value = "http://127.0.0.1:7777")] pub liveion_internal_url: String`
- `#[arg(long = "liveion-secret", env = "LIVEION_SECRET")] pub liveion_secret: Option<String>`
- `#[arg(long = "stun-urls", env = "PUBLIC_STUN_URLS", default_value = "stun:stun.miwifi.com:3478,stun:stun.chat.bilibili.com:3478,stun:stun.cloudflare.com:3478")] pub public_stun_urls: String`
- `#[arg(long = "room-release-secs", env = "ROOM_RELEASE_SECS", default_value_t = 15)] pub room_release_secs: u64`
- `#[arg(long = "max-cover-bytes", env = "MAX_COVER_BYTES", default_value_t = 524_288)] pub max_cover_bytes: usize`
- `#[arg(long = "obs-token-exp-hours", env = "OBS_TOKEN_EXP_HOURS", default_value_t = 24)] pub obs_token_exp_hours: i64`

Implement `AppConfig::load()` (`dotenvy::dotenv().ok()`, `Self::parse()`, `cfg.validate()`), `validate()` (reject `jwt_secret.trim().is_empty()`, `max_cover_bytes == 0`, `jwt_exp_mins <= 0`, `obs_token_exp_hours <= 0`), and `ice_servers()` (split `public_stun_urls` by `,`, trim, drop empties, wrap each into `IceServerConfig { urls: vec![url] }`).

- [ ] **Step 5: Refactor `RepoConfig`, `SqliteRepo`, `DuckDBRepo`, and `src/main.rs`**

- Update `src/repository/config.rs` fields from `Option<&'static str>` to `Option<String>`.
- Remove `static REPO_CFG`, `SQLITE_REPO`, `DUCKDB_REPO`, and `Repository::conn()`. Add `pub fn open(cfg: &RepoConfig) -> Result<Self, Error>` on both `SqliteRepo` and `DuckDBRepo`; in `open()`, if parent directory of `url` is non-empty, call `std::fs::create_dir_all(parent)` before `Connection::open(url)`.
- Update `src/repository/mod.rs` to re-export `Repo` without `REPO` static.
- Update `src/main.rs` to declare `mod config;`, load `AppConfig::load()` (print error to stderr and `std::process::exit(1)` on invalid config), open `Repo::open(&repo_cfg)`, and pass `&cfg.bind_addr`, `cfg.jwt_secret.clone()`, `cfg.jwt_exp_duration()`, `cfg.jwt_long_exp_duration()` to `controller::listen`.

- [ ] **Step 6: Run tests and verify build**

Run: `cargo test config::tests sqlite_impl::tests && cargo check`
Expected: All tests PASS and `cargo check` succeeds with 0 errors.

- [ ] **Step 7: Commit**

```bash
git add Cargo.toml Cargo.lock src/config.rs src/repository/ src/main.rs
git commit -m "feat(config): add clap + dotenvy CLI/env config and runtime Repo::open"
```

---

### Task 2: Media/RTC Signal Models & Room Lifecycle Extensions

**Files:**
- Create: `src/model/chat/signal/event/media.rs`
- Modify: `src/model/chat/signal/event/mod.rs:1-61`
- Modify: `src/model/chat/signal/mod.rs:1-78`
- Create: `src/service/media/types.rs`
- Create: `src/service/media/mod.rs` (initially re-exporting `types`)
- Modify: `src/service/mod.rs:1-10`
- Modify: `src/service/room.rs:1-428`

**Interfaces:**
- Consumes: `crate::config::IceServerConfig` (Task 1).
- Produces:
  - `crate::service::media::{StreamSource, TransportMode, TransportPreference, StreamSession, StreamSummary, RoomCover}`
    - `StreamSource::{Browser, Obs}` (`#[serde(rename_all = "snake_case")]`)
    - `TransportMode::{P2p, Sfu}` (`#[serde(rename_all = "snake_case")]`)
    - `TransportPreference::{Auto { p2p_max_viewers: u8 }, ForceSfu, P2pOnly}`
    - `StreamSession::stream_id_for(room_link: &str, publisher_id: i32, source: StreamSource) -> String` -> `format!("{room_link}__{publisher_id}__{kind}")` where `kind` is `"browser"` or `"obs"`
    - `RoomCover { pub bytes: Bytes, pub content_type: String, pub etag: String, pub updated_at: DateTime<Utc> }`
  - `crate::model::chat::signal::event::media::*` + `Event` variants:
    - `StreamStarted`, `StreamModeChanged`, `StreamEnded`, `RoomCoverUpdated`, `RtcPrepareSfu`, `RtcPeerJoin`, `RtcPeerLeave`, `RtcOffer`, `RtcAnswer`, `RtcIce`, `RtcForceStop` (all `#[serde(rename = "...")]` snake_case matching Spec §5.5)
  - `crate::model::chat::signal::{Payload::RtcClient(ClientRtcSignal), ClientRtcSignal}` (`#[serde(rename = "5")]` on `Payload`; variants `RtcViewerReady`, `RtcOffer`, `RtcAnswer`, `RtcIce`, `RtcP2pFailed`)
  - `Rooms::with_release_duration(dur: Duration) -> Self`
  - `Rooms::cancel_release_task(&self, room_link: &str)` (cancels any pending empty-room reaper task regardless of `user_len`, used when an OBS stream starts in an empty room)
  - `Room::send_to_user(&self, target_user_id: i32, signal: ChatSignal) -> Result<(), RoomError>`
  - `Room::streams(&self) -> &Arc<DashMap<String, StreamSession>>`, `Room::has_active_streams(&self) -> bool`, `Room::active_stream(&self) -> Option<StreamSession>`, `Room::stream_summaries(&self) -> Vec<StreamSummary>`
  - `Room::obs_token_version(&self) -> u64`, `Room::bump_obs_token_version(&self) -> u64`
  - `Room::cover(&self) -> Option<RoomCover>`, `Room::set_cover(&self, cover: RoomCover)`, `Room::clear_cover(&self)`
  - `Rooms::change_host(&self, room_link: &str, new_host_id: i32) -> Result<Option<StreamSession>, RoomError>` (bumps `obs_token_version`, removes & returns previous host's active `StreamSession` if any so caller terminates `liveion` / sends `rtc_force_stop`)
  - `Rooms::leave_room(&self, room_link: &str, user_id: i32) -> Result<Option<StreamSession>, RoomError>` (if leaving host owns an active `Obs` stream: **keeps `host_id`, does NOT call `find_next_host`, does NOT start release timer**; if leaving host owns a `Browser` stream: removes & returns it, broadcasts `stream_ended { reason: "host_left" }`, then runs `find_next_host`/release)
  - `Rooms::post_stream_ended_check(&self, room_link: &str) -> Result<(), RoomError>` (if `user_len == 0 && !has_active_streams` -> `start_release_task`; else if `user_len > 0 && !contains_user(host_id)` -> `find_next_host`)

- [ ] **Step 1: Write failing unit tests for signal serialization, unicast, and OBS/Browser room lifecycle**

In `src/model/chat/signal/mod.rs` (`#[cfg(test)]`):
```rust
#[test]
fn test_client_rtc_signal_roundtrip() {
    let raw = r#"{"id":1,"a":7,"t":"5","p":{"ev":"rtc_offer","d":{"stream_id":"r1__7__browser","target_user_id":9,"sdp":"v=0"}}}"#;
    let sig: Signal = serde_json::from_str(raw).unwrap();
    assert!(matches!(sig.payload(), Payload::RtcClient(ClientRtcSignal::RtcOffer(_))));
}
```
In `src/service/room.rs` (`#[cfg(test)] mod media_lifecycle_tests`):
```rust
#[tokio::test]
async fn test_unicast_send_to_user_only_reaches_target() {
    let rooms = Rooms::with_release_duration(Duration::from_millis(200));
    let room = rooms.create_host_by(1, "R".into()).await;
    let (tx1, mut rx1) = mpsc::channel(16);
    let (tx2, mut rx2) = mpsc::channel(16);
    rooms.join_room(&room.share_link(), 1, tx1).await.unwrap();
    rooms.join_room(&room.share_link(), 2, tx2).await.unwrap();
    while rx1.try_recv().is_ok() {}
    while rx2.try_recv().is_ok() {}
    room.send_to_user(2, ChatSignal::event(1, -1, ChatEvent::rtc_force_stop("s1".into(), "test".into()))).await.unwrap();
    assert!(rx1.try_recv().is_err());
    assert!(rx2.try_recv().is_ok());
}

#[tokio::test]
async fn test_obs_host_disconnect_with_viewers_holds_host_until_obs_ends() {
    let rooms = Rooms::with_release_duration(Duration::from_millis(150));
    let room = rooms.create_host_by(1, "ObsRoom".into()).await;
    let link = room.share_link();
    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, mut rx2) = mpsc::channel(32);
    rooms.join_room(&link, 1, tx1).await.unwrap();
    rooms.join_room(&link, 2, tx2).await.unwrap();

    let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
    room.streams().insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, Some("/session/1".into())));

    // Host closes browser tab while viewer 2 is watching
    let removed = rooms.leave_room(&link, 1).await.unwrap();
    assert!(removed.is_none());
    assert_eq!(room.host_id(), 1);
    assert!(room.has_active_streams());

    // OBS stream later ends while host 1 is still offline -> deferred transfer to viewer 2
    room.streams().remove(&sid);
    let ver_before = room.obs_token_version();
    rooms.post_stream_ended_check(&link).await.unwrap();
    assert_eq!(room.host_id(), 2);
    assert!(room.obs_token_version() > ver_before);
    let _ = rx2.try_recv();
}

#[tokio::test]
async fn test_empty_room_not_released_while_obs_stream_active_then_released_after_stop() {
    let rooms = Rooms::with_release_duration(Duration::from_millis(120));
    let room = rooms.create_host_by(1, "SoloObs".into()).await;
    let link = room.share_link();
    let (tx1, _rx1) = mpsc::channel(16);
    rooms.join_room(&link, 1, tx1).await.unwrap();
    let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
    room.streams().insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, None));

    rooms.leave_room(&link, 1).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rooms.get_room_by_link(&link).is_ok());

    room.streams().remove(&sid);
    rooms.post_stream_ended_check(&link).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rooms.get_room_by_link(&link).is_err());
}

#[tokio::test]
async fn test_browser_host_disconnect_tears_down_stream_and_transfers_host() {
    let rooms = Rooms::with_release_duration(Duration::from_millis(200));
    let room = rooms.create_host_by(1, "BrowserRoom".into()).await;
    let link = room.share_link();
    let (tx1, _rx1) = mpsc::channel(32);
    let (tx2, _rx2) = mpsc::channel(32);
    rooms.join_room(&link, 1, tx1).await.unwrap();
    rooms.join_room(&link, 2, tx2).await.unwrap();

    let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Browser);
    room.streams().insert(sid.clone(), StreamSession::new_browser(sid.clone(), 1, TransportPreference::Auto { p2p_max_viewers: 3 }, TransportMode::P2p));

    let removed = rooms.leave_room(&link, 1).await.unwrap();
    assert!(removed.is_some());
    assert!(!room.has_active_streams());
    assert_eq!(room.host_id(), 2);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test media_lifecycle_tests test_client_rtc_signal_roundtrip`
Expected: FAIL (missing modules/methods).

- [ ] **Step 3: Create `src/service/media/types.rs` and `src/service/media/mod.rs`**

Implement `StreamSource`, `TransportMode`, `TransportPreference`, `StreamSession` (with `stream_id_for`, `new_browser`, `new_obs`, `summary`), `StreamSummary`, `RoomCover` (with `new(bytes, content_type)` generating `Uuid::new_v4().simple().to_string()` ETag), and re-export `IceServerConfig` from `crate::config`. Register `pub mod media;` in `src/service/mod.rs`.

- [ ] **Step 4: Add media/RTC events and `ClientRtcSignal` to `src/model/chat/signal/`**

Create `src/model/chat/signal/event/media.rs` defining all 11 server-to-client `Event` payloads and `ClientRtcSignal` (`#[serde(tag = "ev", content = "d")]`), wire them into `src/model/chat/signal/event/mod.rs` (with constructor helpers like `Event::stream_started`, `Event::stream_mode_changed`, `Event::stream_ended`, `Event::room_cover_updated`, `Event::rtc_prepare_sfu`, `Event::rtc_peer_join`, `Event::rtc_peer_leave`, `Event::rtc_offer`, `Event::rtc_answer`, `Event::rtc_ice`, `Event::rtc_force_stop`) and `src/model/chat/signal/mod.rs` (`Payload::RtcClient(ClientRtcSignal)` as `#[serde(rename = "5")]`).

- [ ] **Step 5: Extend `Room` and `Rooms` in `src/service/room.rs`**

- Add `streams`, `obs_token_version` (init `1`), `cover` to `Room`, and `release_duration: Duration` to `Rooms` (`Rooms::new()` uses `ROOM_RELEASE_DURATION`, `Rooms::with_release_duration(d)` allows config & fast test injection).
- Implement `send_to_user` cloning `mpsc::Sender` before `.await` (never hold `DashMap` guard across `.await`).
- Update `start_release_task` to return `Err(RoomError::RoomNotEmpty)` when `room.user_len() > 0 || room.has_active_streams()`, and inside the spawned release future re-check `room.user_len() == 0 && !room.has_active_streams()` before removing the room (protecting against race with a just-started OBS stream). Add `pub fn cancel_release_task(&self, room_link: &str)` to abort/remove any pending task without requiring `user_len() > 0`.
- Update `change_host` to bump `obs_token_version` and remove/return any active stream belonging to `old_host_id` (Note: update existing stress test `test_host_transfer_stress` call if return type changes from `Result<i32, _>` to `Result<Option<StreamSession>, _>`).
- Update `leave_room` and add `post_stream_ended_check` implementing the exact OBS-retention vs Browser-teardown rules tested in Step 1.

- [ ] **Step 6: Run tests to verify they pass**

Run: `cargo test media_lifecycle_tests test_client_rtc_signal_roundtrip`
Expected: All PASS.

- [ ] **Step 7: Commit**

```bash
git add src/model/chat/signal/ src/service/
git commit -m "feat(room): add media/RTC signals, unicast, cover store, and OBS host-retention lifecycle"
```

---

### Task 3: `MediaService` — `liveion` Client, Mode A Hybrid State Machine & SSE Reconciler

**Files:**
- Create: `src/service/media/client.rs`
- Create: `src/service/media/state_machine.rs`
- Create: `src/service/media/sse.rs`
- Modify: `src/service/media/mod.rs`

**Interfaces:**
- Consumes: `AppConfig` (Task 1), `Rooms`, `Room`, `StreamSession`, `Event` (Task 2).
- Produces:
  - `crate::service::media::ProxyRole::{Whip, Whep}`
  - `crate::service::media::ProxySession { pub upstream_location: String, pub room_link: String, pub stream_id: String, pub owner_user_id: i32, pub role: ProxyRole, pub obs_token_ver: Option<u64> }`
  - `crate::service::media::UpstreamResponse { pub status: reqwest::StatusCode, pub headers: Vec<(String, String)>, pub body: Bytes }`
  - `crate::service::media::MediaService` (`Clone`):
    - `MediaService::new(config: Arc<AppConfig>, rooms: Rooms) -> Self`
    - `MediaService::with_timings(config: Arc<AppConfig>, rooms: Rooms, sfu_cutover_timeout: Duration, p2p_hysteresis: Duration, sse_grace: Duration) -> Self` (injectable durations for fast tests; defaults: `10s`, `15s`, `3s`)
    - `start_browser_stream(&self, room_link: &str, host_id: i32, preference: TransportPreference) -> Result<(String, TransportMode), MediaError>`
    - `update_preference(&self, room_link: &str, host_id: i32, stream_id: &str, preference: TransportPreference) -> Result<TransportMode, MediaError>`
    - `stop_stream(&self, room_link: &str, stream_id: &str, reason: &str) -> Result<(), MediaError>`
    - `teardown_session(&self, room_link: &str, session: StreamSession, reason: &str)` (kills `liveion` resource if present, drops matching `proxy_sessions`, broadcasts `stream_ended`, notifies old browser host with `rtc_force_stop` when reason is `"host_transferred"` or `"replaced"`)
    - `on_viewer_joined(&self, room_link: &str, viewer_id: i32)` (evaluates P2P threshold -> may trigger `rtc_prepare_sfu` + 10s timeout guard)
    - `on_viewer_left(&self, room_link: &str, viewer_id: i32)` (notifies P2P host `rtc_peer_leave`, clears `p2p_failed_viewers`, schedules 15s SFU→P2P hysteresis if eligible)
    - `on_p2p_failed(&self, room_link: &str, stream_id: &str, reporter_id: i32, reason: &str)` (marks viewer in `p2p_failed_viewers`, triggers P2P→SFU cutover when `preference == Auto`)
    - `proxy_whip(&self, room_link: &str, host_id: i32, source: StreamSource, obs_token_ver: Option<u64>, sdp: Bytes, content_type: &str) -> Result<UpstreamResponse, MediaError>`
    - `proxy_whep(&self, room_link: &str, user_id: i32, stream_id: Option<&str>, sdp: Bytes, content_type: &str) -> Result<UpstreamResponse, MediaError>`
    - `proxy_session_patch(&self, proxy_id: &str, caller_id: i32, obs_token_ver: Option<u64>, body: Bytes, content_type: &str, if_match: Option<&str>) -> Result<UpstreamResponse, MediaError>`
    - `proxy_session_delete(&self, proxy_id: &str, caller_id: i32, obs_token_ver: Option<u64>) -> Result<UpstreamResponse, MediaError>`
    - `reconcile_sse_snapshot(&self, active_liveion_stream_ids: &HashSet<String>)`
    - `spawn_sse_sync(&self) -> tokio::task::JoinHandle<()>`

- [ ] **Step 1: Write failing tests for Mode A state machine, hysteresis, timeout guard, and SSE grace window**

In `src/service/media/mod.rs` (`#[cfg(test)] mod tests`):
```rust
#[tokio::test]
async fn test_auto_mode_starts_p2p_and_upgrades_on_threshold_then_recovers_after_hysteresis() {
    // p2p_max_viewers = 1, hysteresis = 150ms, cutover_timeout = 1s
    // 1. Host (1) + Viewer (2) -> start_browser_stream => TransportMode::P2p
    // 2. Viewer (3) joins -> on_viewer_joined sends RtcPrepareSfu to host 1, sets switching_to_sfu = true
    // 3. Mock liveion accepts POST /whip/{sid} -> proxy_whip transitions stream to Sfu & broadcasts StreamModeChanged("sfu")
    // 4. Viewer (3) leaves -> on_viewer_left waits 150ms -> broadcasts StreamModeChanged("p2p")
}

#[tokio::test]
async fn test_p2p_failed_viewer_blocks_hysteresis_until_that_viewer_leaves() {
    // 1. Auto(p2p_max_viewers=3), host 1 + viewer 2 -> P2p
    // 2. on_p2p_failed(viewer=2) -> triggers RtcPrepareSfu; mock liveion WHIP succeeds -> Sfu
    // 3. Viewer 3 joins & leaves (viewer_count=1 <= 3, but viewer 2 is still in p2p_failed_viewers) -> stays Sfu after hysteresis
    // 4. Viewer 2 leaves -> cleared from p2p_failed_viewers -> switches back to P2p after hysteresis
}

#[tokio::test]
async fn test_sfu_cutover_timeout_resets_switching_flag() {
    // cutover_timeout = 100ms; trigger threshold without calling proxy_whip -> after 150ms switching_to_sfu == false and mode remains P2p
}

#[tokio::test]
async fn test_sse_reconciler_honors_grace_period_and_cleans_stale_obs_stream() {
    // Review Focus #2:
    // sse_grace = 150ms; register OBS stream via mock liveion proxy_whip
    // Immediately call reconcile_sse_snapshot(&HashSet::new()) -> stream MUST survive (within grace window)
    // Sleep 200ms, call reconcile_sse_snapshot(&HashSet::new()) -> stream removed, stream_ended broadcast, deferred host transfer runs if host offline
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test service::media::tests`
Expected: FAIL (missing `MediaService` methods).

- [ ] **Step 3: Implement `src/service/media/client.rs`**

Wrap `reqwest::Client` (with 10s request timeout for SDP/DELETE, separate non-timeout streaming client for SSE). Implement helper methods attaching `Authorization: Bearer <secret>` when `config.liveion_secret` is `Some(s)` and `!s.is_empty()`:
- `post_whip(stream_id, sdp, content_type)` -> forwards `POST {base}/whip/{stream_id}`
- `post_whep(stream_id, sdp, content_type)` -> forwards `POST {base}/whep/{stream_id}`
- `patch_session(upstream_location, body, content_type, if_match)` -> resolves relative/absolute `upstream_location` against `base`
- `delete_session(upstream_location)` -> best-effort `DELETE` returning status
- Forward response headers `content-type`, `etag`, `link` (multi-value safe), and return upstream `location` separately for proxy rewriting.

- [ ] **Step 4: Implement `src/service/media/state_machine.rs`**

Implement `MediaService` state transitions:
- `start_browser_stream`: if room already has an active stream, call `teardown_session(..., "replaced")`; compute initial `TransportMode` (`ForceSfu` -> `Sfu`, `P2pOnly` -> `P2p`, `Auto { p2p_max_viewers }` -> `P2p` if `viewer_count <= p2p_max_viewers` else `Sfu`); insert `StreamSession`; if initial mode is `P2p`, immediately broadcast `Event::stream_started` (if `Sfu`, `proxy_whip` broadcasts `stream_started` once WHIP 201 returns so viewers never pull before ingest exists).
- `trigger_sfu_cutover`: atomically guard on `!session.switching_to_sfu && session.transport_mode == P2p`; set `switching_to_sfu = true`, cancel any pending hysteresis task, unicast `Event::rtc_prepare_sfu` to `publisher_id`, and spawn timeout guard (`sfu_cutover_timeout`, default 10s) that resets `switching_to_sfu = false` if still not `Sfu`.
- `schedule_p2p_hysteresis`: cancel any previous hysteresis handle for that room; spawn timer (`p2p_hysteresis`, default 15s) that re-checks `source == Browser`, `preference == Auto { p2p_max_viewers }`, `transport_mode == Sfu`, `viewer_count <= p2p_max_viewers`, and `room.users().iter().all(|u| !session.p2p_failed_viewers.contains(u))`; if still true, transition to `P2p` and broadcast `Event::stream_mode_changed(stream_id, "p2p", "viewer_recovered")`.
- `proxy_whip`: enforce room/host/obs-version checks, auto-teardown conflicting old stream if `source == Obs` or different stream_id, call `client.post_whip`, store `ProxySession` under new `Uuid::new_v4()`, update/insert `StreamSession` with `liveion_resource`, call `rooms.cancel_release_task(room_link)`, broadcast `stream_started` (new) or `stream_mode_changed` (cutover complete), rewrite `Location` to `/rtc/session/{proxy_id}`.
- `proxy_whep`, `proxy_session_patch`, `proxy_session_delete`: enforce `ProxySession` owner match (and for OBS sessions, `obs_token_ver == Some(room.obs_token_version())`); on WHIP `DELETE`, remove stream & `proxy_sessions`, broadcast `stream_ended`, and call `rooms.post_stream_ended_check(&room_link)`.

- [ ] **Step 5: Implement `src/service/media/sse.rs` & wire `src/service/media/mod.rs`**

Implement `spawn_sse_sync`: connects to `{liveion_internal_url}/api/sse/streams` with `Accept: text/event-stream`, parses SSE `data:` JSON frames (supporting both `liveion` array-of-streams `[{"id": "...", "publish": ...}]` and map/object stream snapshots by extracting active stream IDs), calls `reconcile_sse_snapshot(&active_ids)`, reconnects with exponential backoff (`1s -> 2s -> 4s -> 8s -> 10s`).
In `reconcile_sse_snapshot`: for every room stream where `transport_mode == Sfu` and `Utc::now() - session.started_at > sse_grace` (and `liveion_resource.is_some()`), if `!active_ids.contains(&stream_id)`, remove stream + matching `proxy_sessions`, broadcast `Event::stream_ended(stream_id, "source_disconnected")`, and invoke `rooms.post_stream_ended_check(&room_link)`.

- [ ] **Step 6: Run tests to verify they pass**

Run: `cargo test service::media::tests`
Expected: All 4 tests PASS (including mock `liveion` WHIP/WHEP/SSE tests).

- [ ] **Step 7: Commit**

```bash
git add src/service/media/
git commit -m "feat(media): implement MediaService, liveion HTTP/SSE client, and Mode A state machine"
```

---

### Task 4: Room HTTP Endpoints — Auth Fix (`transfer.rs`), Extended `RoomResp`, Cover API, OBS Credentials & Stream Control

**Files:**
- Create: `src/lib.rs`
- Modify: `src/main.rs`
- Modify: `src/controller/jwt.rs:1-195`
- Modify: `src/controller/mod.rs:1-81`
- Modify: `src/controller/http/room/mod.rs:1-30`
- Modify: `src/controller/http/room/response.rs:1-30`
- Modify: `src/controller/http/room/detail.rs:1-28`
- Modify: `src/controller/http/room/transfer.rs:1-26`
- Create: `src/controller/http/room/cover.rs`
- Create: `src/controller/http/room/obs.rs`
- Create: `src/controller/http/room/stream.rs`
- Create: `tests/media_http_api.rs`

**Interfaces:**
- Consumes: `AppConfig` (Task 1), `Rooms`/`Room` (Task 2), `MediaService` (Task 3).
- Produces:
  - `crate::controller::jwt::ObsPublishClaims` (`encode`, `decode`, `verify_for_room(&self, room_link: &str, expected_host_id: i32, expected_ver: u64) -> bool`)
  - `crate::controller::AppState` (adds `pub config: Arc<AppConfig>`, `pub media: MediaService`)
  - `crate::controller::build_router(http_state: AppState, ws_state: AppState) -> Router`
  - `RoomResp` JSON adds: `is_live: bool`, `cover_url: Option<String>`, `streams: Vec<StreamSummary>`, plus `#[serde(skip_serializing_if = "Option::is_none")] ice_servers: Option<Vec<IceServerConfig>>` (populated on `/room/detail`)
  - HTTP routes under `/room`:
    - `GET /room/{id}/cover`, `PUT /room/{id}/cover`, `DELETE /room/{id}/cover`
    - `GET /room/{id}/obs-credentials`, `POST /room/{id}/obs-credentials/reset`
    - `POST /room/{id}/stream/start`, `PATCH /room/{id}/stream/{stream_id}/preference`, `POST /room/{id}/stream/stop`

- [ ] **Step 1: Write failing integration tests in `tests/media_http_api.rs`**

Note: expose library crate (`src/lib.rs` re-exporting `config`, `controller`, `model`, `repository`, `service`) OR keep tests in `src/controller/http/room/tests.rs` — exposing a thin `src/lib.rs` lets `tests/*.rs` integration tests cleanly import `strealome::*`.
Write tests covering:
- `test_transfer_rejects_non_host_with_403_and_allows_host_with_stream_teardown`: user 2 calling `POST /room/transfer` gets `403`; user 1 (host) calling `POST /room/transfer` succeeds (`200`), bumps `obs_token_version`, clears old stream.
- `test_cover_upload_magic_bytes_size_limit_and_etag_304` (Review Focus #3):
  - Non-host `PUT /room/{id}/cover` -> `403`.
  - Host uploads `<script>alert(1)</script>` with `Content-Type: image/png` -> `415 Unsupported Media Type`.
  - Host uploads payload > `max_cover_bytes` -> `413 Payload Too Large`.
  - Host uploads valid minimal PNG bytes (`\x89PNG\r\n\x1a\n...`) -> `200`, broadcasts `room_cover_updated`; `GET /room/{id}/cover` returns `200`, `Content-Type: image/png`, `X-Content-Type-Options: nosniff`, `ETag`; repeat `GET` with `If-None-Match` returns `304 Not Modified`; `DELETE /room/{id}/cover` -> `200`, subsequent `GET` -> `404`.
- `test_obs_credentials_issue_and_reset_invalidates_old_token`: host gets `{ whip_url, bearer_token, expires_at }`; non-host gets `403`; `POST /obs-credentials/reset` bumps version so old `ObsPublishClaims` fails `verify_for_room`.
- `test_room_detail_includes_is_live_cover_url_streams_and_ice_servers` + `test_stream_start_preference_stop_endpoints`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --test media_http_api`
Expected: FAIL (missing `lib.rs` / endpoints).

- [ ] **Step 3: Add thin `src/lib.rs`, extend `Jwt`/`AppState`/`build_router`, and update `src/main.rs`**

- Create `src/lib.rs` exposing `pub mod config; pub mod controller; pub mod model; pub mod repository; pub mod service;` and update `src/main.rs` to use `strealome::*`.
- In `src/controller/jwt.rs`, add `ObsPublishClaims { pub sub: i32, pub room: String, pub ver: u64, pub iat: i64, pub exp: i64, pub dom: JwtDomain }` with `new`, `encode`, `decode`, `verify_for_room`.
- In `src/controller/mod.rs`, add `config: Arc<AppConfig>` and `media: MediaService` to `AppState`, extract `pub fn build_router(http_state: AppState, ws_state: AppState) -> Router`, and update `listen(config: Arc<AppConfig>, repo: Arc<dyn Repository>)` to construct `Rooms::with_release_duration(config.room_release_duration())` and `MediaService::new(config.clone(), rooms.clone())`.

- [ ] **Step 4: Fix `transfer.rs` and extend `response.rs` / `detail.rs`**

- In `src/controller/http/room/transfer.rs`: look up room, check `room.host_id() == jwt.sub` (else return `Response::fail(StatusCode::FORBIDDEN, Some("Only the host can transfer ownership"))`), call `s.rooms.change_host(&target_room, new_host_id).await`, and if `Some(old_stream)` returned, call `s.media.teardown_session(&target_room, old_stream, "host_transferred").await`.
- In `src/controller/http/room/response.rs`: populate `is_live: room.has_active_streams()`, `cover_url: room.cover().map(|c| format!("/room/{}/cover?v={}", room.share_link(), c.etag))`, `streams: room.stream_summaries()`, `ice_servers: None` (plus `with_ice_servers(mut self, servers)` called in `detail.rs`).

- [ ] **Step 5: Implement `cover.rs`, `obs.rs`, `stream.rs` and mount in `room/mod.rs`**

- `cover.rs`: sniff magic bytes (`detect_image_mime(bytes: &[u8]) -> Option<&'static str>` for JPEG `FF D8 FF`, PNG `89 50 4E 47 0D 0A 1A 0A`, WebP `RIFF....WEBP`), enforce `bytes.len() <= state.config.max_cover_bytes` (`413`), set `X-Content-Type-Options: nosniff`, `ETag`, `Cache-Control: private, max-age=60`, `If-None-Match` -> `304`, broadcast `Event::room_cover_updated`. Apply Axum `DefaultBodyLimit::max(state.config.max_cover_bytes + 4096)` (or read `Bytes` with limit check) on the cover PUT route.
- `obs.rs`: `GET /room/{id}/obs-credentials` builds `whip_url = format!("/rtc/whip/{id}")` (frontend prepends `window.location.origin`), signs `ObsPublishClaims` with `state.config.obs_token_exp_duration()`; `POST /room/{id}/obs-credentials/reset` bumps `obs_token_version`, tears down active `Obs` stream if any (`reason = "token_reset"`), returns new credentials.
- `stream.rs`: `POST /room/{id}/stream/start`, `PATCH /room/{id}/stream/{stream_id}/preference`, `POST /room/{id}/stream/stop` delegating to `state.media`.

- [ ] **Step 6: Run tests to verify they pass**

Run: `cargo test --test media_http_api`
Expected: All tests PASS.

- [ ] **Step 7: Commit**

```bash
git add src/lib.rs src/main.rs src/controller/ tests/media_http_api.rs
git commit -m "feat(http): fix transfer auth and add cover, OBS credentials, and stream control APIs"
```

---

### Task 5: Axum RFC 9725 WHIP/WHEP Signaling Proxy & SSE Wiring

**Files:**
- Create: `src/controller/http/rtc/mod.rs`
- Modify: `src/controller/http/mod.rs:1-33`
- Modify: `src/controller/mod.rs` (spawn `media.spawn_sse_sync()` inside `listen`)
- Create: `tests/rtc_proxy.rs`

**Interfaces:**
- Consumes: `Jwt`, `ObsPublishClaims` (Task 4), `MediaService::proxy_whip / proxy_whep / proxy_session_patch / proxy_session_delete` (Task 3).
- Produces:
  - `POST /rtc/whip/{room}` (accepts Cookie `Jwt` OR `Authorization: Bearer <obs_token>`; returns `201 Created`, `Location: /rtc/session/{proxy_id}`, `Content-Type: application/sdp`, upstream `ETag` & `Link` headers)
  - `POST /rtc/whep/{room}` (optional `?stream_id=...`; requires Cookie `Jwt` + `room.contains_user(jwt.sub)`; returns `201 Created`, `Location: /rtc/session/{proxy_id}`, `Content-Type: application/sdp`, upstream `ETag` & `Link`)
  - `PATCH /rtc/session/{proxy_id}` (Cookie `Jwt` OR OBS Bearer; forwards `application/trickle-ice-sdpfrag` & `If-Match`)
  - `DELETE /rtc/session/{proxy_id}` (Cookie `Jwt` OR OBS Bearer; tears down session)

- [ ] **Step 1: Write failing integration tests in `tests/rtc_proxy.rs`**

Spin up an in-process mock `liveion` Axum server on `127.0.0.1:0` implementing `POST /whip/{stream}`, `POST /whep/{stream}`, `PATCH /session/{id}`, `DELETE /session/{id}` (checking upstream `Authorization: Bearer <liveion_secret>` and returning `201 Created` + `Location: /session/{uuid}` + `ETag: "e1"` + `Link: <stun:test:3478>; rel="ice-server"`). Test:
- `test_browser_host_whip_and_member_whep_rewrite_location_and_forward_headers`
- `test_obs_bearer_whip_succeeds_and_rejects_cross_room_or_reset_token` (Review Focus #4: valid OBS token for Room A -> `201` on Room A, `403` on Room B; after `/room/{a}/obs-credentials/reset`, old token gets `401`/`403` on both `POST /rtc/whip/{a}` and `PATCH /rtc/session/{proxy_id}`)
- `test_non_host_whip_and_non_member_whep_rejected_with_403`
- `test_patch_and_delete_enforce_session_owner_and_delete_broadcasts_stream_ended`

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --test rtc_proxy`
Expected: FAIL (`rtc` module does not exist).

- [ ] **Step 3: Implement `src/controller/http/rtc/mod.rs` and mount `/rtc` in `src/controller/http/mod.rs`**

Implement dual auth extraction helper `extract_whip_caller(headers, state, room_link) -> Result<(i32, StreamSource, Option<u64>), StatusCode>`:
- If `Authorization: Bearer <tok>` header present: decode `ObsPublishClaims`, verify `claims.verify_for_room(room_link, room.host_id(), room.obs_token_version())` -> returns `(claims.sub, StreamSource::Obs, Some(claims.ver))`; else `401`/`403`.
- Otherwise extract Cookie `Jwt`, verify `room.host_id() == jwt.sub` -> returns `(jwt.sub, StreamSource::Browser, None)`.
Implement `extract_session_caller(headers, state, room_link) -> Result<(i32, Option<u64>), StatusCode>` for `PATCH`/`DELETE /rtc/session/{proxy_id}`.
Mount `.merge(rtc::route("/rtc"))` in `src/controller/http/mod.rs`, and spawn `let _sse_task = media.spawn_sse_sync();` inside `controller::listen` (aborted cleanly on shutdown).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --test rtc_proxy`
Expected: All 4 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add src/controller/http/rtc/ src/controller/http/mod.rs src/controller/mod.rs tests/rtc_proxy.rs
git commit -m "feat(rtc): add RFC 9725 WHIP/WHEP thin signaling proxy and liveion SSE startup wiring"
```

---

### Task 6: WebSocket Signaling Upgrade (Upstream RTC Routing & `MPSC_BUF_SIZE = 256`)

**Files:**
- Modify: `src/service/chat.rs:1-141`
- Modify: `src/controller/ws/chat.rs:1-31`

**Interfaces:**
- Consumes: `ClientRtcSignal` (Task 2), `Rooms::send_to_user` / `Rooms::leave_room` (Task 2), `MediaService` (Task 3).
- Produces:
  - `crate::service::chat::handle_client_signal(rooms: &Rooms, media: &MediaService, room_link: &str, authed_user_id: i32, signal: &ChatSignal)`
  - `crate::service::chat::handle_websocket(socket: WebSocket, room_link: String, user_id: i32, repo: Arc<dyn Repository>, rooms: Rooms, media: MediaService) -> Result<(), ChatError>`

- [ ] **Step 1: Write failing unit tests for upstream RTC routing and spoofed-sender/target protection**

In `src/service/chat.rs` (`#[cfg(test)] mod tests`):
```rust
#[tokio::test]
async fn test_rtc_offer_overwrites_author_and_unicasts_to_valid_room_member() {
    // Review Focus #5:
    // Host 1 has active P2p stream, viewer 2 is in room, user 99 is NOT in room.
    // Client 1 sends rtc_offer with forged author=999, target_user_id=2 -> delivered to 2 with from_user_id == 1.
    // Client 2 sends rtc_offer targeting user 99 (not in room) -> dropped, nothing sent.
    // Viewer 3 sends rtc_offer targeting viewer 2 (neither is publisher 1) -> dropped, nothing sent.
}

#[tokio::test]
async fn test_rtc_viewer_ready_sends_peer_join_only_to_p2p_publisher() {
    // Viewer 2 sends rtc_viewer_ready for active P2p stream of host 1 -> host 1 receives RtcPeerJoin { stream_id, viewer_id: 2 }.
    // Host 1 sending rtc_viewer_ready for own stream -> ignored.
}

#[tokio::test]
async fn test_rtc_p2p_failed_triggers_media_service_sfu_cutover() {
    // Viewer 2 sends rtc_p2p_failed -> host 1 receives RtcPrepareSfu.
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test service::chat::tests`
Expected: FAIL (`handle_client_signal` not defined).

- [ ] **Step 3: Upgrade `src/service/chat.rs` and `src/controller/ws/chat.rs`**

- Raise `MPSC_BUF_SIZE` from `32` to `256`.
- Implement `pub async fn handle_client_signal(...)`:
  - `Payload::Ping` -> existing `ping_pong` reply;
  - `Payload::RtcClient(rtc)` -> look up room & verify `room.contains_user(authed_user_id)` and active `StreamSession` matching `stream_id`:
    - `RtcViewerReady { stream_id }`: require `authed_user_id != session.publisher_id` and `session.transport_mode == TransportMode::P2p`; unicast `Event::rtc_peer_join(stream_id, authed_user_id)` to `session.publisher_id`.
    - `RtcOffer` / `RtcAnswer` / `RtcIce`: require `room.contains_user(target_user_id)`, `target_user_id != authed_user_id`, and `(authed_user_id == session.publisher_id || target_user_id == session.publisher_id)`; stamp `from_user_id = authed_user_id` (NEVER trust payload author); unicast corresponding `Event` to `target_user_id`.
    - `RtcP2pFailed { stream_id, reason }`: invoke `media.on_p2p_failed(room_link, &stream_id, authed_user_id, &reason).await`.
- In `handle_websocket`:
  - After `rooms.join_room(...)`, call `media.on_viewer_joined(&room_link, user_id).await`;
  - Inside `recv_fut`, dispatch every parsed `ChatSignal` via `handle_client_signal`;
  - On disconnect cleanup, capture `let torn_down = rooms.leave_room(&room_link, user_id).await.ok().flatten();`; if `Some(browser_stream)` returned, call `media.teardown_session(&room_link, browser_stream, "host_left").await`; otherwise call `media.on_viewer_left(&room_link, user_id).await`.
- Update `src/controller/ws/chat.rs` to pass `s.media` into `chat::handle_websocket`.

- [ ] **Step 4: Run full Rust test suite**

Run: `cargo test`
Expected: All backend unit + integration tests PASS.

- [ ] **Step 5: Commit**

```bash
git add src/service/chat.rs src/controller/ws/chat.rs
git commit -m "feat(ws): route upstream RTC signaling, enforce sender/room auth, and wire MediaService lifecycle"
```

---

### Task 7: Frontend Refactor Foundation — Delete SRS, Split Core Modules (`api.js`, `ws-client.js`, `chat.js`) & Update `stream.html` Markup

**Files:**
- Delete: `frontend/public/srs.sdk.js`
- Create: `frontend/public/js/api.js`
- Create: `frontend/public/js/ws-client.js`
- Create: `frontend/public/js/chat.js`
- Create: `frontend/public/js/main.js` (initial wiring; media modules integrated in Tasks 8–9)
- Modify: `frontend/stream.html`
- Create: `tests/frontend_assets.rs`

**Interfaces:**
- Consumes: All backend HTTP & WS APIs from Tasks 4–6.
- Produces:
  - `api.js`: `getRoomIdFromUrl()`, `fetchProfile()`, `fetchRoomDetail(roomId)`, `fetchWsToken()`, `fetchUserDetails(roomId, userId)`, `fetchViewersList(roomId)`, `sendChatMessage(roomId, content)`, `updateRoomName(roomId, name)`, `transferHost(roomId, targetId)`, `uploadRoomCover(roomId, blob)`, `deleteRoomCover(roomId)`, `fetchObsCredentials(roomId)`, `resetObsCredentials(roomId)`, `startBrowserStream(roomId, opts)`, `updateStreamPreference(roomId, streamId, opts)`, `stopStream(roomId)`, `logout()`
  - `ws-client.js`: `class RoomWsClient` (`connect(roomId, token)`, `close()`, `on(eventName, handler)`, `sendRtc(ev, data)` sending `{ id, a, t: "5", p: { ev, d: data } }`, automatic `ws:`/`wss:` protocol detection, 30s heartbeat + 10s pong timeout, exponential backoff reconnect)
  - `chat.js`: `initChatUI({ roomId, currentUser, ws, onHostChanged, onRoomNameChanged })`, `showToast`, `showSuccessToast`, `showWarningToast`, `showErrorToast`, `formatTime`

- [ ] **Step 1: Write failing asset & module integrity test in `tests/frontend_assets.rs`**

Test using Axum `build_router` + `tower::ServiceExt::oneshot`:
- `GET /public/srs.sdk.js` returns `404`.
- `GET /public/js/api.js`, `/public/js/ws-client.js`, `/public/js/chat.js`, `/public/js/main.js` return `200` with `javascript` in `Content-Type`.
- `frontend/stream.html` contains `<script type="module" src="/public/js/main.js">` and does NOT contain `srs.sdk.js`, `SrsRtcPlayerAsync`, or `/api/v1/streams/`.
- `frontend/stream.html` contains the required DOM IDs for the new UI (`broadcastBtn`, `stopLiveHeaderBtn`, `broadcastModal`, `liveStatusCapsule`, `statsPopover`, `hostLiveBar`, `obsStageCard`, `offlineCoverBackdrop`, `offlineStartLiveBtn`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test frontend_assets`
Expected: FAIL (`srs.sdk.js` still exists, `/public/js/*` return 404).

- [ ] **Step 3: Delete `frontend/public/srs.sdk.js` and implement `api.js`, `ws-client.js`, `chat.js`**

- Remove `frontend/public/srs.sdk.js`.
- Write `frontend/public/js/api.js` implementing all HTTP API wrappers using native `fetch` (JSON error unwrapping matching `Response { success, payload }`).
- Write `frontend/public/js/ws-client.js` with protocol auto-detect (`location.protocol === 'https:' ? 'wss:' : 'ws:'`), `Ping`/`Pong` heartbeat, event dispatch for all `t === "4"` events (`join`, `leave`, `chat`, `transfer`, `room_name_updated`, `room_cover_updated`, `stream_started`, `stream_mode_changed`, `stream_ended`, `rtc_*`), and `sendRtc(ev, d)` sending `t: "5"`.
- Migrate chat, viewers list, host transfer button, inline room name editing, emoji style selector, dark/light theme toggle, toasts, keyboard shortcuts, and mobile viewport handling out of `stream.html` into `frontend/public/js/chat.js` cleanly.

- [ ] **Step 4: Update `frontend/stream.html` markup & wire `main.js`**

- Remove `<script src="/public/srs.sdk.js"></script>` and the 1,580-line inline `<script>` block (keep only the tiny pre-paint theme init script in `<head>`).
- Keep Stream Alone's CSS variables and layout intact.
- Replace `#tutorialBtn` + `#tutorialModal` with:
  - Header host controls (`#broadcastBtn`「开始直播」/「直播设置」, `#stopLiveHeaderBtn` 红色「结束直播」, hidden for non-hosts);
  - Stage additions: `#offlineCoverBackdrop`, `#offlineStartLiveBtn` (host-only), `#obsStageCard` (with `#obsPreviewToggleBtn`「拉流预览（静音）」& `#obsForceStopBtn`), `#liveStatusCapsule` + `#statsPopover`, `#hostLiveBar` (无缝切换画面、麦克风静音、热调码率滑块、直播设置);
  - Two-column `#broadcastModal` matching the approved V2 prototype (Browser Live tab + OBS WHIP tab, 16:9 preview box, mic VU meter + local monitor toggle, unified title input + cover preview/upload/capture/clear, source cards, 4 scene presets, audio mixer rows, collapsible advanced settings).
- Load `<script type="module" src="/public/js/main.js"></script>` at bottom of `<body>`.

- [ ] **Step 5: Run tests & static JS syntax/import check**

Run: `cargo test --test frontend_assets` and verify module imports/exports resolve with `python3` check script.
Expected: All PASS.

- [ ] **Step 6: Commit**

```bash
git add -A frontend/ tests/frontend_assets.rs
git commit -m "refactor(frontend): remove SRS SDK, split core ES modules, and add broadcast panel markup"
```

---

### Task 8: Frontend Media Capture, Web Audio Mixer & RFC 9725 WHIP/WHEP Client

**Files:**
- Create: `frontend/public/js/capture.js`
- Create: `frontend/public/js/whip-whep.js`
- Modify: `tests/frontend_assets.rs`

**Interfaces:**
- Consumes: browser `navigator.mediaDevices`, `AudioContext`, `RTCPeerConnection`.
- Produces:
  - `capture.js`: `class MediaCaptureManager`:
    - `listDevices() -> Promise<{ cameras, mics }>`
    - `startCameraPreview({ deviceId, resolution, fps }) -> Promise<MediaStream>`
    - `startScreenPreview({ resolution, fps, systemAudio }) -> Promise<MediaStream>`
    - `startMicPreview({ deviceId, audioMode, gain, localMonitor }) -> Promise<MediaStream>`
    - `attachVuMeter(callback: (level0to1: number) => void)` / `detachVuMeter()`
    - `setAudioMix({ systemGain, micGain, micMuted, localMonitor })`
    - `buildBroadcastStream(settings) -> Promise<MediaStream>` (reuses active preview video track without second `getDisplayMedia` prompt; mixes system + mic via `AudioContext` + `MediaStreamAudioDestinationNode` when both active, or passes single track directly; applies `videoTrack.contentHint` = `'motion'|'detail'|''`)
    - `switchVideoTrack(source, settings) -> Promise<MediaStreamTrack>` (for live `replaceTrack`)
    - `captureCoverBlob(videoEl, { maxWidth: 1280, maxHeight: 720, quality: 0.82 }) -> Promise<Blob>` (also `compressImageFile(fileOrBlob)` for upload/`Ctrl+V` paste)
    - `stopPreviewOnly()`, `stopAll()` (calls `.stop()` on every track and closes `AudioContext` cleanly)
  - `whip-whep.js`:
    - `getSupportedVideoCodecs() -> Array<'H264'|'VP9'|'AV1'>` (via `RTCRtpSender.getCapabilities('video')`)
    - `class WhipPublisher`: `start({ whipUrl, stream, iceServers, maxBitrateBps, codec, degradationPreference })`, `setMaxBitrate(bps)`, `replaceVideoTrack(track)`, `getStats()`, `stop()` (sends `DELETE` to returned `Location` header)
    - `class WhepPlayer`: `start({ whepUrl, iceServers, onTrack, onConnectionStateChange })`, `getStats()`, `stop()` (sends `DELETE` to returned `Location`)

- [ ] **Step 1: Add asset checks for `capture.js` and `whip-whep.js` to `tests/frontend_assets.rs`**

Assert `/public/js/capture.js` and `/public/js/whip-whep.js` return `200` and export the expected classes/functions.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test frontend_assets`
Expected: FAIL (`404` on `capture.js` and `whip-whep.js`).

- [ ] **Step 3: Implement `frontend/public/js/capture.js`**

- Support resolution constraints (`native` = no max cap, `1440p` = 2560×1440, `1080p` = 1920×1080, `720p` = 1280×720) and `frameRate: { ideal: fps, max: fps }`.
- For audio processing mode: `voice` sets `echoCancellation: true, noiseSuppression: true, autoGainControl: true`; `music` disables all three and requests `channelCount: 2`.
- Hook `videoTrack.onended` so clicking the browser's built-in "Stop sharing" bar invokes a registered `onTrackEnded` callback cleanly.
- Ensure `stopPreviewOnly()` / `stopAll()` reliably stop every `MediaStreamTrack` and close `AudioContext` so zero browser red-dot indicators remain after cancelling the modal.

- [ ] **Step 4: Implement `frontend/public/js/whip-whep.js`**

- Implement standard RFC 9725 WHIP/WHEP negotiation: create `RTCPeerConnection({ iceServers })`, apply codec preference via `transceiver.setCodecPreferences` when `codec !== 'auto'`, apply `maxBitrate` & `degradationPreference` (`maintain-framerate` for `motion`, `maintain-resolution` for `detail`, `balanced` for `balanced`) via `sender.setParameters`, `POST` SDP Offer (`Content-Type: application/sdp`, `credentials: 'same-origin'`), capture `Location` and `ETag`, send Trickle ICE candidates via `PATCH` (`Content-Type: application/trickle-ice-sdpfrag`, `If-Match: etag`) queued until `Location` is received, and `DELETE` on `stop()` (using `keepalive: true` on `pagehide`).
- Include helper `extractRtcStats(pc, direction: 'outbound'|'inbound')` returning `{ bitrateKbps, width, height, fps, codec, rttMs, packetLossPct, candidatePairType }`.

- [ ] **Step 5: Run tests & verify**

Run: `cargo test --test frontend_assets`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add frontend/public/js/capture.js frontend/public/js/whip-whep.js tests/frontend_assets.rs
git commit -m "feat(frontend): add media capture/audio mixer and RFC 9725 WHIP/WHEP client"
```

---

### Task 9: Frontend P2P Manager, Stage Player, Broadcast Panel & Full `main.js` Integration

**Files:**
- Create: `frontend/public/js/p2p-manager.js`
- Create: `frontend/public/js/player.js`
- Create: `frontend/public/js/broadcast-panel.js`
- Modify: `frontend/public/js/main.js`
- Modify: `tests/frontend_assets.rs`

**Interfaces:**
- Consumes: `api.js`, `ws-client.js`, `chat.js` (Task 7), `capture.js`, `whip-whep.js` (Task 8).
- Produces:
  - `p2p-manager.js`:
    - `class P2pHostManager`: `init({ streamId, stream, iceServers, ws, encodingOpts })`, `handlePeerJoin(viewerId)`, `handleAnswer(fromId, sdp)`, `handleIce(fromId, candidate)`, `handlePeerLeave(viewerId)`, `setMaxBitrate(bps)`, `replaceVideoTrack(track)`, `getStats()`, `closeAllWithGrace(graceMs = 3000)`, `closeAll()`
    - `class P2pViewerManager`: `start({ streamId, iceServers, ws, onTrack, onConnected, onFailed })`, `handleOffer(fromId, sdp)`, `handleIce(fromId, candidate)`, `getStats()`, `close()` (triggers `onFailed` on `iceConnectionState === 'failed'` or 8s connection timeout -> sends `rtc_p2p_failed`)
  - `player.js`:
    - `class StagePlayer`: `setOffline({ isHost, coverUrl, title })`, `setBrowserHostPreview(stream, startedAt)`, `setObsHostStage({ coverUrl, startedAt, onTogglePreview, onForceStop })`, `attachRemoteStream(stream, startedAt)` (Make-Before-Break seamless `video.srcObject` swap preserving mute/volume), `updateStatsBadge({ mode, viewerCount, stats, source })`, `setCover(coverUrl)`
  - `broadcast-panel.js`:
    - `class BroadcastPanel`: manages modal open/close (auto-releasing preview tracks on close), Browser Live & OBS WHIP tabs, presets + collapsible advanced settings persisted to `localStorage` (`strealome_broadcast_prefs_v1`), `Ctrl+V` paste cover handler, file picker cover upload, frame-snap cover capture, live host control bar (`无缝切换画面`, `麦克风静音`, `热调码率`, `结束直播`)

- [ ] **Step 1: Expand `tests/frontend_assets.rs` to validate complete ES Module graph & DOM contract**

Verify all 9 `/public/js/*.js` files return `200` and add a static check verifying:
- Every `import ... from './foo.js'` in `frontend/public/js/*.js` resolves to an existing file;
- Every named import matches an exported symbol in the target file;
- No unresolved references to removed `srs.sdk.js` or `/api/v1/streams/`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test frontend_assets`
Expected: FAIL (`p2p-manager.js`, `player.js`, `broadcast-panel.js` missing).

- [ ] **Step 3: Implement `frontend/public/js/p2p-manager.js`**

- Host 1-to-N: on `handlePeerJoin(viewerId)`, create `RTCPeerConnection({ iceServers })`, add all tracks from local `stream`, apply `codec` / `maxBitrateBps` / `degradationPreference`, send `rtc_offer` via `ws.sendRtc('rtc_offer', { stream_id, target_user_id: viewerId, sdp })`; trickle ICE via `ws.sendRtc('rtc_ice', ...)`.
- Viewer 1-to-1: send `ws.sendRtc('rtc_viewer_ready', { stream_id })`; start 8-second connection watchdog timer; on `handleOffer`, set remote description, create & send `rtc_answer`; on `iceConnectionState === 'connected' | 'completed'` cancel watchdog; on `'failed'` or watchdog expiry send `ws.sendRtc('rtc_p2p_failed', { stream_id, reason })`.
- Aggregate `getStats()` every 1s using `extractRtcStats` from `whip-whep.js`.

- [ ] **Step 4: Implement `frontend/public/js/player.js`**

- Implement the 4 distinct stage modes:
  1. `offline`: shows cover backdrop (blurred/dimmed when `coverUrl` present, solid dark otherwise), title, "当前无人直播", and host-only「开始直播」button.
  2. `browser-host`: binds local `MediaStream` to `<video muted>` with "本地静音预览中" tag; shows `#hostLiveBar`; NEVER opens WHEP.
  3. `obs-host`: default state shows `#obsStageCard` over cover backdrop with `SFU (OBS) · 观看人数 · 推流时长` capsule +「开启静音预览」button +「强制结束推流」button; clicking preview opens a muted `WhepPlayer` on demand and populates diagnostic popover stats; clicking again closes WHEP immediately.
  4. `viewer`: Make-Before-Break `srcObject` replacement (keep old stream playing until new P2P or WHEP `ontrack` arrives, then swap & dispose old transport), mute/volume/PiP/fullscreen/toast/duration timer, clickable `#liveStatusCapsule` toggling `#statsPopover`.

- [ ] **Step 5: Implement `frontend/public/js/broadcast-panel.js` and wire complete lifecycle in `frontend/public/js/main.js`**

- Persist all browser broadcast settings in `localStorage` (`source`, `preset`, `res`, `fps`, `bitrateMbps`, `codec`, `hint`, `audioMode`, `sysAudio`, `sysGain`, `micAudio`, `micGain`, `transport`, `p2pLimit`) and auto-populate supported codecs from `getSupportedVideoCodecs()` (disabling unsupported codecs with label).
- Wire `Ctrl+V` clipboard image paste inside the modal, file upload, and「截取此帧作封面」to `capture.compressImageFile` / `captureCoverBlob` -> `api.uploadRoomCover`.
- Wire `main.js` to coordinate:
  - Initial `/room/detail` hydration (`streams`, `cover_url`, `ice_servers`, `host_id`) -> if stream already live on join, immediately enter `obs-host` / `viewer` playback (P2P sends `rtc_viewer_ready`; SFU starts `WhepPlayer`);
  - WS events: `stream_started`, `stream_mode_changed` (Make-Before-Break cutover for both P2P→SFU and SFU→P2P!), `stream_ended`, `room_cover_updated`, `rtc_prepare_sfu` (host starts `WhipPublisher` reusing active `MediaStream`, keeps P2P alive until `stream_mode_changed(sfu)` then `closeAllWithGrace(3000)`), `rtc_peer_join/leave/offer/answer/ice`, `rtc_force_stop`, `transfer` (updates host UI visibility cleanly).
  - Clean `beforeunload` / `pagehide` teardown of browser broadcast tracks & WHIP/WHEP sessions.

- [ ] **Step 6: Run tests & JS syntax check**

Run: `cargo test --test frontend_assets`
Expected: PASS (all 9 modules served, imports/exports valid, DOM IDs verified).

- [ ] **Step 7: Commit**

```bash
git add frontend/public/js/ frontend/stream.html tests/frontend_assets.rs
git commit -m "feat(frontend): implement P2P manager, stage player, broadcast panel, and hybrid cutover"
```

---

### Task 10: Home Page Room Cards Upgrade (`frontend/index.html`)

**Files:**
- Modify: `frontend/index.html:370-530`
- Modify: `tests/frontend_assets.rs`

**Interfaces:**
- Consumes: `GET /room/my` returning extended `RoomResp` (`is_live`, `cover_url`, `member_cnt`, `share_link`, `name`, `host_name`, `created_at`) from Task 4.
- Produces: Updated room cards on `index.html`.

- [ ] **Step 1: Add test assertion to `tests/frontend_assets.rs`**

Assert `frontend/index.html` references `apiRoom.is_live` and `apiRoom.cover_url`, and no longer uses `apiRoom.hosting ? 'live' : 'offline'`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test frontend_assets`
Expected: FAIL.

- [ ] **Step 3: Update `frontend/index.html`**

- Map `isLive: Boolean(apiRoom.is_live)` and `coverUrl: apiRoom.cover_url || null` in `_fetchAndProcessRoomsFromServer()`.
- In `createRoomCard(room)`:
  - Render a 16:9 cover header (`<img src="${room.coverUrl}" ...>` with `onerror` fallback to dark placeholder) when `coverUrl` is set (and sleek compact header when not set), with `直播中` (red pulsing dot) vs `未开播` badge and online viewer count;
  - Always render the「进入房间」button regardless of `isLive` or `hosting` (fixing the bug where non-host cards hid the button).
  - Safely escape `room.name` / `room.creator` text before inserting into card HTML (prevent XSS from room titles).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --test frontend_assets`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add frontend/index.html tests/frontend_assets.rs
git commit -m "feat(frontend): show real live status and cover thumbnails on home room cards"
```

---

### Task 11: Containerization & Infrastructure-as-Code (`Dockerfile`, `deploy/`)

**Files:**
- Modify: `Dockerfile:1-30`
- Modify: `.gitignore`
- Create: `deploy/docker-compose.yml`
- Create: `deploy/Caddyfile`
- Create: `deploy/live777.toml`
- Create: `deploy/.env.example`

**Interfaces:**
- Consumes: All CLI/env variable names defined in `src/config.rs` (Task 1) and `liveion` endpoints from Tasks 3 & 5.
- Produces: Complete self-contained deployment stack (`cp deploy/.env.example deploy/.env && docker compose -f deploy/docker-compose.yml up -d`).

- [ ] **Step 1: Verify `live777` latest stable image tag and `live777.toml` schema**

Before writing `deploy/live777.toml` and `deploy/docker-compose.yml`, verify the exact `ghcr.io/binbat/live777-server` release tag and `liveion` config keys (`[server]`, `ice_addrs` / `udp_mux` / `tcp_mux`, `[[ice_servers]]`, `[auth]`) from the `binbat/live777` repository so zero deprecated keys are shipped.

- [ ] **Step 2: Update `Dockerfile` and `.gitignore`**

- `Dockerfile`:
  - Builder stage: `rust:1-bookworm`, cache dependencies cleanly with dummy `src/main.rs` + `src/lib.rs`, build `--release`.
  - Final stage: `debian:bookworm-slim`, install `ca-certificates` (for TLS if needed) and `libsqlite3-0`, copy `/usr/src/strealome/target/release/strealome`, `frontend/`, create `/usr/local/bin/res` mount point, `EXPOSE 56657`, `ENTRYPOINT ["./strealome"]`.
- `.gitignore`: append `deploy/.env` and `deploy/data/`.

- [ ] **Step 3: Create `deploy/docker-compose.yml`, `deploy/Caddyfile`, `deploy/live777.toml`, and `deploy/.env.example`**

- `deploy/docker-compose.yml`:
  - Services: `caddy` (`caddy:2-alpine`), `strealome` (built from `..`), `live777` (`ghcr.io/binbat/live777-server:<pinned-tag>`).
  - All 3 services use `network_mode: host`, `restart: unless-stopped`.
  - `strealome` loads `env_file: .env`, mounts `./data:/usr/local/bin/res`.
  - `caddy` loads `DOMAIN` from `.env`, mounts `./Caddyfile:/etc/caddy/Caddyfile:ro`, `caddy_data:/data`, `caddy_config:/config`.
  - `live777` mounts `./live777.toml:/etc/live777/live777.toml:ro`.
- `deploy/Caddyfile`:
  - `{$DOMAIN}` site block reverse-proxying all requests (including `/ws/*`, `/rtc/*`) to `127.0.0.1:56657` with `flush_interval -1` for low-latency streaming/SSE compatibility.
- `deploy/live777.toml`:
  - `[server]` `bind = "127.0.0.1:7777"` (loopback only).
  - Explicit unified ICE UDP + TCP-mux port binding (e.g. `3478`) and explicit `[[ice_servers]]` public STUN so US West server supports both UDP and ICE-TCP across China↔US routes.
  - `[auth]` matching `LIVEION_SECRET` (documented with clear instructions to synchronize with `.env`).
- `deploy/.env.example`:
  - Document every single env var from `src/config.rs` (`DOMAIN`, `BIND_ADDR`, `JWT_SECRET`, `JWT_EXP_MINS`, `JWT_LONG_EXP_DAYS`, `DB_PATH`, `LIVEION_INTERNAL_URL`, `LIVEION_SECRET`, `PUBLIC_STUN_URLS`, `ROOM_RELEASE_SECS`, `MAX_COVER_BYTES`, `OBS_TOKEN_EXP_HOURS`).

- [ ] **Step 4: Run final full verification**

Run:
1. `cargo test` — all unit, HTTP API, RTC proxy, WS signaling, and frontend asset tests PASS.
2. `cargo check --all-targets` — zero compile errors.
3. Cross-check via script that every `env = "..."` in `src/config.rs` appears in `deploy/.env.example`, and that `strealome --help` runs and prints every expected flag/env option cleanly (`cargo run -- --help`).

- [ ] **Step 5: Commit**

```bash
git add Dockerfile .gitignore deploy/
git commit -m "chore(deploy): update Dockerfile and add Caddy + live777 docker-compose stack"
```
