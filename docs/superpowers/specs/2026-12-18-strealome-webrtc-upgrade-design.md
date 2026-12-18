# Strealome WebRTC 升级与 live777 协同设计文档

- **日期**: 2026-12-18
- **适用仓库**: `strealome`（Rust Axum 0.8 + Tokio + 原生静态前端）
- **选定方案**: 方案 A（Axum 薄代理 WHIP/WHEP 信令 + 后端主控流状态机 + 原生 ES Modules）
- **状态**: 已确认

---

## 1. 意图与背景（Intent & Why）

Strealome 是面向熟人小圈子（单房 ≤ 10 人）的轻量级实时直播与聊天平台，主要场景为**一起打游戏、看代码/开发协作**。旧版项目存在以下核心痛点：

1. **开播门槛高**：强依赖每次手动拉起 OBS 并配置特定 RTMP 参数（`baseline + zerolatency`）推流到外挂 SRS，缺乏浏览器原生屏幕共享 / 摄像头直推能力。
2. **媒体面与业务面完全割裂**：
   - 媒体服务（SRS）配置未纳入仓库；
   - 前端每 3 秒轮询暴露在外网的 `/api/v1/streams/` 判断是否开播，拉流使用旧版 `srs.sdk.js` 私有协议；
   - 推流零鉴权（直接用房间号当 RTMP Stream Key），存在推流劫持隐患；
   - [transfer.rs](file:///home/dev/strealome2/src/controller/http/room/transfer.rs) 缺少房主权限校验、[main.rs](file:///home/dev/strealome2/src/main.rs) 硬编码 JWT 密钥 `"secret"`、15 秒空房回收不感知活跃流、[index.html](file:///home/dev/strealome2/frontend/index.html) 用 `hosting` 假装直播状态。
3. **部署网络特征未被利用**：目标部署在**美西尽力优化线路机房（10Gbps 共享带宽、已解析独立域名 + Caddy 自动签证书）**。如果国内朋友间小人数观看全部绕行美西中转，延迟高（RTT ~140–180ms）且白白消耗机房跨境流量；而人数增多、跨 NAT 失败、高码率或 OBS 推流时，美西 10G SFU 又能提供极充裕的兜底分发能力。
4. **前端单文件膨胀**：[stream.html](file:///home/dev/strealome2/frontend/stream.html) 已达 2,666 行，难以承载浏览器采集、音频混音、P2P 多连接与 P2P↔SFU 切换逻辑。

---

## 2. 目标、非目标与反目标

### 2.1 目标（Goals）
- **媒体底座升级**：以 Rust 编写的 `live777`（核心引擎 `liveion`）彻底替换 SRS，统一采用标准 **WHIP / WHEP**，全面纳入 `deploy/` 编排并配置 Caddy 自动 HTTPS。
- **浏览器直推与直观开播体验**：
  - 房主无需拉起 OBS，直接在浏览器共享「屏幕 / 窗口」或「摄像头」开播，支持系统声音 + 麦克风混音；
  - 提供**开播前实时预览**（摄像头即切即预览 + 镜像切换、屏幕选定预览、麦克风实时电平条 + 可选本地耳返）、**场景预设**（游戏流畅 / 开发清晰 / 省流 / 自定义）、可折叠**高级设置**（自动记忆）与**播中热操控**（无缝切换画面、热调码率、麦静音、传输状态诊断）；
  - 统一**直播标题**（与现有房间名合并）并新增**直播封面**（支持本地上传、`Ctrl+V` 粘贴、预览画面一键截帧，展示在主页卡片与房间等待页）。
- **保留高阶 OBS 路径**：支持 OBS 30+ 原生 WHIP 推流，配备仅当前房主可用的可重置短效 Bearer Token；OBS 推流期间全程保留房主身份，刷新甚至关闭网页均不中断 OBS 推流。
- **模式 A 混合传输（P2P 优先 + SFU 自动兜底）**：小人数优先国内 P2P 直连降延迟省流量；超过房主设定的人数阈值、任意观众 P2P 穿透失败、或房主手动选择「强制走 SFU」时，无缝切换至美西 `live777` SFU（显式开启 ICE UDP + TCP 复用以抗跨境晚高峰 UDP QoS）。
- **单人开播初版 + 多流演进预留**：初版限定同一时刻仅当前房主可推 1 路流，但后端流状态表、命名空间与 WebSocket 信令消息体统一按 `stream_id` 设计，后续扩展多人同时推流无需重写核心协议。
- **前端模块化但保留原味**：将 `stream.html` 拆分为原生 ES Modules（`frontend/public/js/`），不引入重型前端框架与打包链，保留 Stream Alone 现有的极简亮/暗色 UI 风格。
- **补齐既有安全与生命周期缺口**：修复越权转房主、移除硬编码密钥、修复空房回收误杀活跃流、房主转移强制终止旧房主流、修复主页卡片真实直播态。

### 2.2 非目标（Non-Goals，v1 明确不做）
- 多人同时推流的权限模型与多宫格前端界面（仅底层预留 `stream_id`）。
- 浏览器端「屏幕 + 摄像头画中画」Canvas 合成。
- RTMP 推流兼容、HLS / LL-HLS / HTTP-FLV 降级播放、服务端转码与录制回放。
- 引入 React / Vue / Vite / Node 前端构建工具链。
- 房间元数据或直播封面持久化落库/落盘（房间本身保持内存临时生命周期）。
- 自建独立 TURN 中继服务（v1 以 P2P STUN + 美西 `live777` SFU UDP/TCP 复用作为通用 NAT 兜底）。

### 2.3 反目标（Anti-Goals，以下情况视为设计失败）
- 将 `liveion` HTTP 管理口或无房间鉴权的 WHIP/WHEP 端口直接暴露到公网。
- 默认将主播自己的流从远端 SFU 回拉一遍浪费带宽（浏览器推流强制走本地静音预览；OBS 推流默认显示状态/封面卡片，仅在房主主动点击「拉流预览（静音）」时按需拉流）。
- OBS 主播刷新或关闭浏览器页面导致房主身份被意外移交、房间被误回收或 OBS 推流被迫中断。
- 房主在开播面板预览完摄像头/麦克风后点取消，浏览器依然残留设备占用红点。
- 国内 P2P 硬编码海外不可达的 Google STUN 导致直连大面积失败。

---

## 3. 约束条件（Constraints）

- **现有后端栈**：Rust 2024 Edition、`axum 0.8.4`（含 `ws`）、`tokio 1.45`、`dashmap`、`jsonwebtoken`（HS256）、SQLite/DuckDB（仅用户表落库，房间全在内存）。
- **现有静态托管**：[public.rs](file:///home/dev/strealome2/src/controller/http/static/public.rs) 通过 `tower_http::services::ServeDir` 托管 `frontend/public`，页面通过模板替换 `{{USERNAME}}`（[stream.rs](file:///home/dev/strealome2/src/controller/http/static/stream.rs)）提供。
- **部署环境**：美西优化线路 Linux VPS，10Gbps 共享带宽，具备公网独立域名，由仓库内 Caddy 自动签发 HTTPS 证书（浏览器 `getDisplayMedia` 强制要求 HTTPS / `localhost`）。
- **跨境与 `live777` 特性约束**：
  - 新版 `live777`（`liveion`）默认不含公网 STUN（出厂仅 LAN host candidates），公网部署必须在 `live777.toml` 显式配置 `[[ice_servers]]` 并开启 ICE UDP + TCP 复用；
  - 浏览器 P2P 使用的 STUN 列表需可通过环境变量配置，默认内置国内可达的公网 STUN 节点。
- **浏览器安全约束**：`getDisplayMedia` 必须由用户手势触发，无法在授权前静默预览桌面。

---

## 4. 方案比选（Approaches）

在确定设计前评估了 3 个可行架构（自研内嵌 `str0m` SFU 因工程量过大、保留 SRS/RTMP 因与诉求不符已在前期排除）：

| 方案 | 核心机制 | 优点 | 代价 / 权衡 |
| :--- | :--- | :--- | :--- |
| **方案 A（已选定）** | **Axum 薄代理 WHIP/WHEP 信令** + `liveion` 仅内网 + SSE 兜底 + 后端主控流状态机 + **原生 ES Modules** | 权限闭环最严（OBS Token 可即时吊销、转移房主直接强踢旧会话）；状态单一真相源；零前端构建负担 | Axum 需实现约 200 行标准 RFC 9725 WHIP/WHEP HTTP 头转发（`Location`/`ETag`/`Link`）并保障 OBS 30+ 兼容；原生 JS 无编译期类型检查 |
| 方案 B | Caddy 直通 `liveion` + 共享 HS256 JWT + 主播前端主导 P2P↔SFU 决策 | Axum 无需代理 SDP，零 WHIP 协议适配工作 | `liveion` 原生 JWT 为服务级验签，不感知房间归属与房主变更，重置 Token 后旧凭证在过期前仍可用；前后端流状态易分裂 |
| 方案 C | 方案 A 后端底座 + 前端引入轻量化 Vite + TypeScript（无框架） | P2P 状态机与信令协议有编译期类型护航，可顺手去掉 Tailwind CDN / jQuery | 引入 `package.json`/Node 构建链与多阶段 Docker 构建，失去零构建直改的极简体验 |

用户确认采用 **方案 A**。

---

## 5. 详细系统设计

### 5.1 总体网络与进程拓扑

全部组件部署在同一台美西 Linux VPS，采用 `network_mode: host` 避免 Docker NAT 转发与大端口范围 UDP 代理开销，同时通过回环监听严格收口内网控制面：

```text
                        ┌──────────────────────────────────────────────┐
 浏览器 / OBS ──HTTPS──►│ Caddy (:80 / :443, 自动 TLS)                  │
                        └──────────────────────┬───────────────────────┘
                                               │ http://127.0.0.1:56657
                                               ▼
                        ┌──────────────────────────────────────────────┐
                        │ strealome (Rust Axum, 127.0.0.1:56657)       │
                        │ - 房间 / 用户 / 聊天 / 封面托管               │
                        │ - WS 信令 (广播 + 单播 + 上行转发)            │
                        │ - WHIP/WHEP HTTP 薄代理 (鉴权 & 会话映射)     │
                        │ - 后台 SSE 订阅 liveion 同步流状态            │
                        └──────────────────────┬───────────────────────┘
                                               │ http://127.0.0.1:7777 (仅 SDP / SSE / DELETE)
                                               ▼
                        ┌──────────────────────────────────────────────┐
                        │ live777 / liveion (HTTP 127.0.0.1:7777)      │
                        │ - WebRTC ICE UDP + TCP-mux 直连公网           │
                        └──────────────────────▲───────────────────────┘
                                               │
 浏览器 / OBS ◄══════ WebRTC 音视频媒体直连 liveion（零媒体流量过 Axum）═════╝
 （小人数国内场景下，浏览器与浏览器直接走 P2P，不经过美西机房）
```

### 5.2 配置管理与存量安全/生命周期修复

1. **CLI 参数与环境变量配置（`clap` + `dotenvy`，替代 [main.rs](file:///home/dev/strealome2/src/main.rs) 硬编码）**：
   - 启动时先调用 `dotenvy::dotenv().ok()` 自动加载 `.env`（若存在），再由 `clap`（`derive` + `env`）统一解析命令行参数与环境变量（优先级：CLI Flag > 环境变量/`.env` > 合理默认值），支持 `--help` 自文档化；
   - 全部可配置参数剥离为结构化 `AppConfig`：
     - `--bind` / `BIND_ADDR`：监听地址，默认 `127.0.0.1:56657`（本地/容器可配 `0.0.0.0:56657`）；
     - `--jwt-secret` / `JWT_SECRET`：**必填**（缺失或空字符串时直接报错退出，杜绝硬编码 `"secret"`）[设计决策]；
     - `--jwt-exp-mins` / `JWT_EXP_MINS`：常规/WS JWT 过期分钟数，默认 `300`；
     - `--jwt-long-exp-days` / `JWT_LONG_EXP_DAYS`：记住登录长效 JWT 天数，默认 `7`；
     - `--db-path` / `DB_PATH`：数据库路径，默认 `res/sqlite.db`（同时改造 `RepoConfig` 与 `SqliteRepo`/`DuckDBRepo` 支持运行时传入配置，移除编译期 `static REPO_CFG`）；
     - `--liveion-url` / `LIVEION_INTERNAL_URL`：内网 `liveion` 地址，默认 `http://127.0.0.1:7777`；
     - `--liveion-secret` / `LIVEION_SECRET`：访问内网 `liveion` API 的可选共享密钥（与 `live777.toml` 中 `[auth]` 对齐）；
     - `--stun-urls` / `PUBLIC_STUN_URLS`：逗号分隔的浏览器 P2P STUN 列表，默认内置国内可达节点（`stun:stun.miwifi.com:3478,stun:stun.chat.bilibili.com:3478,stun:stun.cloudflare.com:3478`）[设计决策]；
     - `--room-release-secs` / `ROOM_RELEASE_SECS`：空房回收延迟秒数，默认 `15`；
     - `--max-cover-bytes` / `MAX_COVER_BYTES`：封面大小上限字节数，默认 `524288`（512 KB）；
     - `--obs-token-exp-hours` / `OBS_TOKEN_EXP_HOURS`：OBS WHIP Bearer Token 有效小时数，默认 `24`。
2. **修复越权转移房主（[transfer.rs](file:///home/dev/strealome2/src/controller/http/room/transfer.rs)）**：
   - 强校验 `room.host_id() == jwt.sub`，否则返回 `403 Forbidden`；
   - 转移成功后：递增 `obs_token_version` 使旧房主 OBS Token 立即失效；若旧房主有活跃流，按 5.4 节流程强制停止（浏览器流单播 `rtc_force_stop`，SFU/OBS 流调 `liveion` `DELETE`）并广播 `stream_ended`。
3. **修复空房回收与 OBS 断线联动（[room.rs](file:///home/dev/strealome2/src/service/room.rs)）**：
   - 仅当 `room.user_len() == 0 && !room.has_active_streams()` 时启动/执行回收任务；
   - OBS 推流期间若房主 WS 断开（刷新或关闭网页），全程保留 `host_id` 与 OBS 推流，不执行 `find_next_host` 也不触发空房回收；
   - 当某路 OBS 流结束（`DELETE`、主动停止或 `liveion` SSE 检测到断流）时：若此时 `room.user_len() == 0`，启动空房回收计时器；若房内仍有观众但原房主已离线（`!room.users.contains_key(&host_id)`），则延迟执行 `find_next_host` 顺延移交房主（并递增 `obs_token_version`）；
   - 房间真正销毁时，异步清理任何残留的 `liveion` 会话与代理映射，同时自然释放内存中的 `RoomCover`。
4. **修复 `Dockerfile`**：基础镜像升级为 `debian:bookworm-slim`，`EXPOSE 56657` 与实际端口一致。

### 5.3 核心数据结构（预留多流演进）

#### `Room` 扩展字段（[room.rs](file:///home/dev/strealome2/src/service/room.rs)）
- `streams: Arc<DashMap<String, StreamSession>>`：以 `stream_id` 为键。v1 业务校验限制同一房间最多 1 条活跃流且发布者必须为当前 `host_id`；流命名空间统一为 `{room_link}__{publisher_id}__{kind}`（`kind` 为 `browser` 或 `obs`），直接作为 `liveion` 的 stream ID，天然避免跨房撞名并为多人多流留好结构。
- `obs_token_version: Arc<AtomicU64>`：初始为 `1`，在房主点击「重置 Token」或房主转移时自增，实现 OBS Bearer Token 的秒级主动吊销。
- `cover: Arc<RwLock<Option<RoomCover>>>`：
  - `RoomCover { bytes: Bytes, content_type: String, etag: String, updated_at: DateTime<Utc> }`
  - 服务端限制单张 ≤ `512 KB`，仅允许 `image/jpeg`、`image/png`、`image/webp`（校验魔数或 Content-Type）[设计决策]。

#### `StreamSession`
```rust
pub struct StreamSession {
    pub stream_id: String,                    // "{room_link}__{publisher_id}__{browser|obs}"
    pub publisher_id: i32,
    pub source: StreamSource,                 // Browser | Obs
    pub preference: TransportPreference,      // Auto { p2p_max_viewers: u8 } | ForceSfu | P2pOnly
    pub transport_mode: TransportMode,        // P2p | Sfu
    pub switching_to_sfu: bool,               // 正在执行 P2P -> SFU 无缝切换中
    pub liveion_resource: Option<String>,     // liveion 返回的 WHIP session 路径（用于 DELETE 踢流）
    pub p2p_failed_viewers: DashSet<i32>,     // 记录发生 P2P 失败的观众，避免回切抖动
    pub started_at: DateTime<Utc>,
}
```

#### `RoomResp` 兼容扩展（[response.rs](file:///home/dev/strealome2/src/controller/http/room/response.rs)）
保留全部原有字段（`name`, `hosting`, `host_id`, `host_name`, `share_link`, `member_cnt`, `created_at`），新增：
- `is_live: bool`（`!room.streams.is_empty()`，彻底取代 `index.html` 旧版误用 `hosting` 判断直播态的逻辑）
- `cover_url: Option<String>`（有封面时返回 `"/room/{share_link}/cover?v={etag}"`）
- `streams: Vec<StreamSummary>`（每项含 `stream_id`, `publisher_id`, `source`, `transport_mode`, `started_at`）
- `ice_servers: Vec<IceServerConfig>`（在 `/room/detail` 返回，供前端构造 `RTCPeerConnection`）

### 5.4 HTTP 接口与 Axum WHIP/WHEP 薄代理

#### 新增业务 HTTP 接口
| 方法与路径 | 鉴权 | 说明 |
| :--- | :--- | :--- |
| `GET /room/{id}/cover` | Cookie `Jwt` | 返回封面二进制与 `Content-Type`、`ETag`；支持 `If-None-Match` 返回 `304`，无封面返回 `404`。 |
| `PUT /room/{id}/cover` | Cookie `Jwt` + **仅房主** | 接收原始图片二进制（≤ 512KB，前端 Canvas 已压至 ≤ 1280×720），更新 `Room.cover` 并广播 `room_cover_updated`。 |
| `DELETE /room/{id}/cover` | Cookie `Jwt` + **仅房主** | 清空 `Room.cover` 并广播 `room_cover_updated { cover_url: null }`。 |
| `GET /room/{id}/obs-credentials` | Cookie `Jwt` + **仅房主** | 返回当前有效 OBS 推流凭证 `{ whip_url, bearer_token, expires_at }`；Token 绑定 `sub=host_id`、`room=id`、`ver=obs_token_version`、`role="obs_publish"`，有效期 24 小时 [设计决策]。 |
| `POST /room/{id}/obs-credentials/reset` | Cookie `Jwt` + **仅房主** | 递增 `obs_token_version`，若当前有活跃 OBS 流则同步踢断，返回新凭证。 |
| `POST /room/{id}/stream/start` | Cookie `Jwt` + **仅房主** | 浏览器开播声明：携带 `{ preference: "auto"|"sfu"|"p2p", p2p_max_viewers?: 1..=6 }`。若已有旧流则先清理旧流；后端结合当前房间人数立即计算初始 `transport_mode`（`P2p` 或 `Sfu`），注册 `StreamSession`，返回 `{ stream_id, transport_mode, whip_url }`；若初始模式为 `P2p`，立即广播 `stream_started`（若为 `Sfu`，等随后 WHIP 建连成功再广播，避免观众过早拉空流）。 |
| `PATCH /room/{id}/stream/{stream_id}/preference` | Cookie `Jwt` + **仅房主** | 播中修改传输偏好或 P2P 阈值，触发重新评估是否切换模式。 |
| `POST /room/{id}/stream/stop` | Cookie `Jwt` + **仅房主** | 房主主动结束直播：关闭可能存在的 `liveion` WHIP 会话，移除 `StreamSession`，广播 `stream_ended`。 |

#### Axum WHIP / WHEP 薄代理（遵循 RFC 9725 / WHEP 草案）
为防止外部直接操纵 `liveion` 会话路径，Axum 维护内存映射 `proxy_sessions: DashMap<String, ProxySession>`（`proxy_id` 为随机 UUID，`ProxySession` 记录 `upstream_location`, `room_link`, `stream_id`, `owner_user_id`, `role: Whip|Whep`, `obs_token_ver: Option<u64>`）：

- **`POST /rtc/whip/{room}`**（支持两种鉴权：浏览器房主的 Cookie `Jwt`，或 OBS 的 `Authorization: Bearer <obs_token>`）：
  1. 校验调用者确为当前房主；若是 OBS Bearer Token，额外校验 `room == {room}` 且 `ver == room.obs_token_version()`；
  2. 解析目标 `stream_id`：浏览器路径复用已声明的 `{room}__{host}__browser`，OBS 路径使用 `{room}__{host}__obs`（若房间已有其他活跃流，先清理旧流并广播 `stream_ended`）；
  3. 向内网 `{LIVEION_INTERNAL_URL}/whip/{stream_id}` 透传 `POST` 请求体（`Content-Type: application/sdp`），附带内网 `Authorization`（如已配 `LIVEION_SECRET`）；
  4. 收到 `liveion` 返回 `201 Created` 后：解析上游 `Location` 头，注册 `proxy_id -> ProxySession`，更新/创建 `StreamSession`（写入 `liveion_resource`、取消空房回收计时器）；
  5. 若为新开播的 SFU / OBS 流，广播 `stream_started`；若为 `switching_to_sfu` 切换完成，将 `transport_mode` 置为 `Sfu` 并广播 `stream_mode_changed`；
  6. 将上游响应透传给客户端，把 `Location` 头改写为 `/rtc/session/{proxy_id}`，原样保留 `Content-Type`、`ETag`、`Link`（ICE Server 头）及 SDP Answer。
- **`POST /rtc/whep/{room}`**（校验 Cookie `Jwt` 且用户已加入房间 `room.contains_user(jwt.sub)`；允许 OBS 房主在主动点开「拉流预览（静音）」时按需拉取自己的流，浏览器主播不会调用此接口拉取自己）：
  1. 查询房间当前活跃且处于 `Sfu`（或 `switching_to_sfu` 已建连）状态的 `StreamSession`（可选 query `?stream_id=...` 预留多流，v1 默认取当前唯一流）；无活跃 SFU 流返回 `404`；
  2. 透传 SDP Offer 至 `{LIVEION_INTERNAL_URL}/whep/{stream_id}`；
  3. 记录 `proxy_id -> ProxySession`，改写 `Location` 为 `/rtc/session/{proxy_id}` 后透传返回。
- **`PATCH /rtc/session/{proxy_id}`**（Trickle ICE）与 **`DELETE /rtc/session/{proxy_id}`**（主动断流）：
  1. 校验请求者身份匹配 `ProxySession.owner_user_id`（Cookie 或 OBS Bearer，OBS 需额外校验 `obs_token_ver` 仍有效）；
  2. 原样转发 `Content-Type`（如 `application/trickle-ice-sdpfrag`）、`If-Match` 与 Body 到 `liveion` 的 `upstream_location`；
  3. 若为 `Whip` 会话的 `DELETE`，同步移除 `proxy_session` 与 `StreamSession` 并广播 `stream_ended`，随后执行 5.2 节的 OBS 停播后检查（无人则启动空房回收，有人且房主已离线则顺延 `find_next_host`）。

#### `liveion` SSE 后台同步任务
- 应用启动时起一个常驻 Tokio 后台任务，订阅 `{LIVEION_INTERNAL_URL}/api/sse/streams`，断线后按指数退避（1s → 2s → 4s → 上限 10s）自动重连。
- 每次收到流快照，与各房间的 `StreamSession`（仅 `transport_mode == Sfu` 且建连已超过 3 秒宽限期的会话，防止刚 `POST` 建连尚未出现在快照的竞态）比对：
  - 若 `liveion` 中该流已消失（例如 OBS 崩溃、主播断网强关页），自动清理 `StreamSession` 与关联 `proxy_sessions`，广播 `stream_ended { reason: "source_disconnected" }`，并执行 5.2 节停播后检查（无人则启动空房回收，有人且原房主已离线则顺延 `find_next_host`）。
  - 若后台任务因 `liveion` 重启而重连，按新快照做一次全量对齐，避免出现僵尸流。

### 5.5 WebSocket 信令扩展与 P2P ↔ SFU 状态机

#### 通道改造（[room.rs](file:///home/dev/strealome2/src/service/room.rs)、[chat.rs](file:///home/dev/strealome2/src/service/chat.rs)）
- `MPSC_BUF_SIZE` 由 `32` 提升至 `256`，防止 ICE Candidate 突发阻塞 WS 发送任务 [设计决策]。
- `Room` 新增**单播方法** `send_to_user(&self, target_user_id: i32, signal: ChatSignal)`（先克隆 `mpsc::Sender` 立即释放 `DashMap` 分片读锁后再发送，避免跨 `.await` 持锁）。
- 兼容现有 `Signal { id, a, t, p }` 帧结构：
  - **服务端 → 客户端新增 `Event`（`t: "4"`）**：
    - `stream_started { stream_id, publisher_id, source, transport_mode, started_at }`（广播）
    - `stream_mode_changed { stream_id, transport_mode, reason }`（广播）
    - `stream_ended { stream_id, reason }`（广播）
    - `room_cover_updated { cover_url }`（广播）
    - `rtc_prepare_sfu { stream_id, reason, whip_url }`（单播给房主：指令房主发起 WHIP 推流，准备无缝切 SFU）
    - `rtc_peer_join { stream_id, viewer_id }`（单播给房主：通知房主向该观众发起 P2P Offer）
    - `rtc_peer_leave { stream_id, viewer_id }`（单播给房主：关闭对应 P2P 连接）
    - `rtc_offer { stream_id, from_user_id, target_user_id, sdp }`（单播）
    - `rtc_answer { stream_id, from_user_id, target_user_id, sdp }`（单播）
    - `rtc_ice { stream_id, from_user_id, target_user_id, candidate }`（单播）
    - `rtc_force_stop { stream_id, reason }`（单播给旧房主：停止本地采集与推流）
  - **客户端 → 服务端新增上行消息（在 `chat.rs` `recv_fut` 解析，服务端强制用已鉴权的 `user_id` 覆盖 `from_user_id`，不信任客户端声明）**：
    - `rtc_viewer_ready { stream_id }`：观众进房或收到 `stream_started(p2p)` 后就绪，后端校验该流确为 `P2p` 模式且非主播本人后，单播 `rtc_peer_join` 给主播。
    - `rtc_offer` / `rtc_answer` / `rtc_ice`：后端校验双方均在同房间且涉及当前活跃流的发布者后，单播转发至 `target_user_id`。
    - `rtc_p2p_failed { stream_id, reason }`：观众或主播上报某条 P2P 连接 ICE 失败或超时（8 秒未 `connected`）。
- **断线联动**：当 `chat.rs` 中某用户 WS 断开执行 `leave_room` 时：
  - 若断开者是当前 `Browser` 流的发布者：后端立刻清理该流（含可能的 `liveion` WHIP 会话）并广播 `stream_ended { reason: "host_left" }`，随后按原规则执行 `find_next_host`（若仍有观众）或启动空房回收（若无人）；
  - 若断开者是当前 `Obs` 流的发布者：**无论房内是否有其他观众，均在 OBS 推流期间全程保留其 `host_id` 与活跃 OBS 流**（不调用 `find_next_host`，也不启动空房回收），允许房主刷新页面甚至直接关掉浏览器专心打游戏；仅当该 OBS 流后续结束且此时原房主仍不在房内时，才在停播清理路径中顺延调用 `find_next_host`（若仍有观众）或启动空房回收（若无人）；
  - 若断开者是普通观众：单播 `rtc_peer_leave` 给 P2P 主播，并从 `p2p_failed_viewers` 移除该用户。

#### 模式 A 混合切换状态机（Make-Before-Break 无缝切换）
1. **初始模式判定**：
   - `source == Obs` → 固定 `Sfu`。
   - `source == Browser`：
     - `ForceSfu` → 立即 `Sfu`；
     - `P2pOnly` → 固定 `P2p`（不做自动降级，若观众建连失败则客户端提示切换到智能/SFU）；
     - `Auto { p2p_max_viewers }`（默认 `3`，范围 `1..=6`）：`viewer_count = room.user_len().saturating_sub(1)`；`viewer_count <= p2p_max_viewers` 则 `P2p`，否则 `Sfu`。
2. **P2P → SFU 升级触发条件**（`preference == Auto` 且当前 `transport_mode == P2p`）：
   - 新观众加入导致 `viewer_count > p2p_max_viewers`（`reason = "threshold"`）；
   - 任意观众上报 `rtc_p2p_failed`（将该观众记入 `p2p_failed_viewers`，`reason = "ice_fallback"`）；
   - 房主播中把偏好改为 `ForceSfu` 或调低 `p2p_max_viewers` 低于当前观众数（`reason = "host_preference"`）。
3. **Make-Before-Break 切换时序（观众端接近零黑屏）**：
   1. 后端将 `StreamSession.switching_to_sfu = true`，向房主单播 `rtc_prepare_sfu { stream_id, reason, whip_url }`；
   2. 房主浏览器复用现有本地 `MediaStream` 音视频轨道，直接发起 `POST /rtc/whip/{room}` 与 `liveion` 建连（此时旧 P2P 连接**仍保持播放**）；
   3. `POST /rtc/whip/{room}` 成功后，后端将 `transport_mode` 更新为 `Sfu`、`switching_to_sfu = false`，并向全房广播 `stream_mode_changed { stream_id, transport_mode: "sfu", reason }`；
   4. 观众收到广播后新建 `RTCPeerConnection` 走 `/rtc/whep/{room}` 拉流，待新流 `ontrack` 收到有效轨道后替换 `video.srcObject`，随即关闭旧 P2P `RTCPeerConnection`；
   5. 房主在收到 `stream_mode_changed(sfu)` 后保留旧 P2P 最多 3 秒宽限期（或待所有观众 P2P 自行断开）后统一关闭旧 P2P 连接。
   - **异常兜底**：若房主在 10 秒内未能完成 WHIP 推流，`switching_to_sfu` 复位并向房主提示“切换 SFU 失败，保持当前路径”，避免状态卡死 [设计决策]。
4. **SFU → P2P 回切防抖（Hysteresis）**[设计决策]：
   - 当 `source == Browser`、`preference == Auto` 且当前处于 `Sfu` 时：若观众离开后满足 `viewer_count <= p2p_max_viewers` 且**当前在线观众中无人位于 `p2p_failed_viewers`**，等待 **15 秒**防抖窗口确认条件持续成立后，后端广播 `stream_mode_changed { transport_mode: "p2p", reason: "viewer_recovered" }`；观众发起 P2P 建连并切回画面后，房主关闭 WHIP `DELETE /rtc/session/{proxy_id}`。
   - 若房主在播中主动切回 `P2pOnly`，立即触发回切。

### 5.6 前端模块拆分与交互设计

#### 模块目录结构（原生 ES Modules，零构建）
删除 [srs.sdk.js](file:///home/dev/strealome2/frontend/public/srs.sdk.js) 与 3 秒轮询，[stream.html](file:///home/dev/strealome2/frontend/stream.html) 仅保留语义化 HTML 骨架、CSS 变量样式与 `<script type="module" src="/public/js/main.js"></script>`：

```text
frontend/public/js/
├── main.js             # 页面入口：初始化状态、协调 WS / 播放器 / 开播面板 / 聊天
├── api.js              # HTTP 封装（room/detail、cover 上传删除、obs 凭证、stream 控制）
├── ws-client.js        # 房间 WS（自动适配 ws/wss、心跳、重连、事件派发、RTC 上行）
├── capture.js          # 采集与混音（屏幕/摄像头、Web Audio 系统+麦混音、VU 电平、本地耳返、clean stop）
├── whip-whep.js        # 标准 WHIP 推流 / WHEP 拉流（Trickle ICE PATCH、DELETE、编码偏好、热改码率、replaceTrack）
├── p2p-manager.js      # P2P 主播 1-to-N 与观众 1-to-1 管理（8s 超时上报、Make-Before-Break、getStats 采样）
├── player.js           # 舞台渲染（主播本地静音预览 / 观众播放、封面 poster/背景、音量/PiP/全屏、状态胶囊）
├── broadcast-panel.js  # 左右双栏开播面板（预览舞台、VU 条、标题/封面、预设与高级设置 localStorage 持久化、OBS 选项卡、播中控制栏）
└── chat.js             # 原有聊天、在线用户、房主转移、房间名编辑、Emoji、主题、Toast 与快捷键
```

#### 开播面板与播中操控要点（已通过原型确认）
- **入口**：顶栏仅房主可见「开始直播」（播中切换为「直播设置」+ 红色「结束直播」）；无流时中间「当前无人直播」遮罩对房主额外展示「开始直播」快捷按钮，对观众保持原样。
- **开播面板（左右双栏，移动端自动单栏堆叠）**：
  - **浏览器直推选项卡**：
    - 左栏：16:9 实时预览框（选摄像头自动拉起预览并支持设备切换与镜像开关；选屏幕提供「先选屏预览」不二次弹窗和右下角「选屏并直接开播」一步直达）+ 麦克风实时分段电平条（`AnalyserNode`）与默认关闭的「本地耳返试听」+ **直播标题**（与房间名统一，修改即调用 `PUT /room/{id}/name` 同步）+ **直播封面**（本地上传 / 面板内 `Ctrl+V` 粘贴截图 / 从预览画面一键截帧 / 清除，前端 Canvas 自动压缩到 ≤ 1280×720 JPEG/WebP）。
    - 右栏：画面来源（屏幕/窗口 vs 摄像头，初版不含画中画）、4 档场景预设（`游戏流畅 1080p·60fps·6M·motion`、`开发清晰 原生·30fps·4M·detail`、`省流 720p·30fps·2M`、`自定义`）、音频混音（系统声与麦克风独立开关、设备选择、音量滑块）、可折叠高级设置（分辨率上限、帧率、最大码率 1.5–15 Mbps、优先编码器自动探测浏览器硬编能力 H.264/VP9/AV1、弱网退化策略 `contentHint` + `degradationPreference`、人声降噪 vs 原声立体声、传输模式 `智能混合 / 强制 SFU / 仅 P2P`、P2P 人数阈值 1–6 及预估家宽上行提示）。
    - **设备释放硬性要求**：取消/关闭未开播的弹窗、或切走摄像头来源时，立刻 `stop()` 所有预览轨道并关闭 `AudioContext`。
  - **OBS / 外部推流选项卡**：共用顶部标题与封面编辑；展示当前房主专属 WHIP URL 与短效 Bearer Token（一键复制 + 一键重置）、OBS 30+ 极简配置说明（关闭 B 帧、优先硬编、4000–8000 Kbps 建议）以及当前外部流在线状态与强制断开按钮。
- **主播舞台与播中热操控**：
  - **浏览器主播**：直接绑定本地 `MediaStream` 到 `<video muted>`，绝不回拉远端流，并通过本地出站 `RTCPeerConnection` 的 `getStats()` 驱动左上角状态胶囊与诊断浮层；播中底部控制条提供房主专属控件：**无缝切换画面**（`sender.replaceTrack` 同时更新全部活跃 P2P 和/或 WHIP 发送轨）、**麦克风一键静音**、**热调最大码率**（`sender.setParameters` 即时生效）。
  - **OBS 主播**：默认**不自动回拉 WHEP**，主画面展示以当前封面（或极简暗色）为背景的「OBS 推流中」状态卡片，左上角状态胶囊显示 `SFU (OBS) · 观看人数 · 推流时长`；卡片与控制栏提供显式开关 **「拉流预览（静音）」**（开启后按需拉取静音 WHEP 流用于画质/码率自检，同时诊断浮层展示实时分辨率/帧率/码率/RTT，随时可关闭以释放美西回程下行带宽）以及「强制结束推流」按钮。
  - **观众端**：左上角状态胶囊与点击展开的诊断浮层（传输路径 `P2P / SFU`、编码器、实际分辨率与帧率、接收码率、RTT/丢包）始终可用。
- **主页卡片同步升级（[index.html](file:///home/dev/strealome2/frontend/index.html)）**：
  - 改用后端返回的真实 `is_live` 字段渲染「直播中 / 未开播」徽标；房间无论是否开播均可点击进入（修复原版非 `hosting` 隐藏“进入房间”按钮的缺陷）；当 `cover_url` 存在时在卡片顶部展示 16:9 封面图。

### 5.7 仓库化部署编排（`deploy/`）

在仓库新增 `deploy/` 目录，实现 `cp .env.example .env && docker compose up -d` 开箱即用：
- `deploy/docker-compose.yml`：编排 `caddy`、`strealome`、`live777` 三个服务（Linux 宿主机 `network_mode: host`），挂载持久化卷（SQLite 数据目录与 Caddy 证书目录）。
- `deploy/Caddyfile`：基于 `{$DOMAIN}` 自动签发与续期 HTTPS 证书，反向代理全部路由（含 `/ws/*` WebSocket 与 `/rtc/*` WHIP/WHEP）到 `127.0.0.1:56657`。
- `deploy/live777.toml`：
  - `[server]` 绑定 `127.0.0.1:7777`（禁止公网直连）；
  - 显式配置公网 ICE UDP + TCP 复用端口（如 `3478` 或可配端口），并显式配置 `[[ice_servers]]` 公网 STUN，确保美西 10G 机房对国内晚高峰跨境网络同时具备 UDP 与 ICE-TCP 穿透能力；
  - `[auth]` 启用内网密钥鉴权与 Axum `LIVEION_SECRET` 匹配。
- `deploy/.env.example`：列出全部必填/可选环境变量与国内 STUN 推荐默认值。

---

## 6. 留给实现者决定的细节（Left to the Builder）

以下实现细节可由开发计划与实施阶段自行敲定，无需反复回访需求方：
- Rust 后端 `src/service/media/`、`src/controller/http/rtc/`、`src/controller/http/room/cover.rs` 等内部模块拆分与错误码细节；
- `live777-server` 容器镜像的具体固定版本号（实施时校验 `ghcr.io/binbat/live777-server` 最新稳定 tag 及对应 `live777.toml` 字段名）；
- 前端 ES Modules 内部事件总线方式、CSS 细节类名、`getStats()` 采样周期（建议 1s）及音频混音器兼容边界（如系统声未勾选时免混音直传）；
- 单元测试、集成测试与模拟 `liveion` HTTP/SSE 行为的测试桩编写方式；
- WS 断线自动重连的退避节奏与 UI 提示文案润色。
