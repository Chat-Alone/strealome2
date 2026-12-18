# Strealome CI、自动化 E2E 测试与阿里云 ACR 镜像发布设计文档

- **日期**: 2026-12-18
- **适用分支**: `feat/webrtc-upgrade`（与 WebRTC & `live777` 升级一同合入 `main`）
- **选定方案**: 方案 A（Bun + TypeScript + Playwright 全真浏览器 WebRTC + 真实 `live777` 容器 E2E + GitHub Actions CI & 阿里云 ACR 发布）
- **状态**: 已评审，待最终批准

---

## 1. 意图与背景（Intent & Why）

Strealome 已完成基于 `live777`（WHIP/WHEP）与模式 A（P2P 优先 + SFU 自动兜底）的前后端重构，并拥有 75 项 Rust 单元测试与集成测试。但目前存在三大缺口：

1. **旧工作流已失效且与新架构脱节**：旧 [.github/workflows/ci-cd.yml](file:///home/dev/strealome2/.worktrees/feat-webrtc-upgrade/.github/workflows/ci-cd.yml) 使用早已停止维护的 `actions-rs/toolchain@v1`，且注释中遗留了过时的单容器部署片段，需要彻底删除并从零重写。
2. **缺少真实浏览器与真实 `live777` 的端到端验证**：Rust 侧测试覆盖了 HTTP/WS 协议与 Mock `liveion`，但前端 9 个原生 ES Modules 的真实 DOM 交互、Web Audio 混音、多浏览器 P2P 穿透出画、超阈值切真实 `live777` SFU（WHIP/WHEP）以及 OBS WHIP 断网保房主与按需预览等关键行为，尚未实现自动化验证。
3. **缺少自动化镜像构建与 ACR 发布闭环**：需要将验证通过后的 `strealome` 容器镜像自动构建并推送到阿里云 ACR，供美西生产机房按需 `docker compose pull && up -d` 升级（暂不做自动 SSH CD，降低密钥托管风险）。

---

## 2. 目标、非目标与反目标

### 2.1 目标（Goals）
- **全新 GitHub Actions CI（`.github/workflows/ci.yml`）**：彻底删除旧 `.github/workflows/ci-cd.yml`，建立清晰的三段流水线：`rust-test` → `e2e` → `docker-acr`。
- **Rust 单元测试与构建门禁**：`cargo check --all-targets` + 全量 `cargo test`（含并发压测与 HTTP/RTC/前端资产契约测试），复用 `Swatinem/rust-cache@v2` 缓存加速，并产出 `strealome` 二进制供 E2E Job 直接复用（避免二次编译）。
- **独立 `e2e/` 自动化测试套件（Bun + TypeScript + Playwright）**：
  - 与 `frontend/` 彻底隔离，不破坏前端零构建约定，也不进入生产 Docker 镜像（纳入 `.dockerignore`）；
  - 启动真实 `strealome` 进程 + 真实 `live777-server` 容器，以多隔离浏览器上下文（Chromium `--use-fake-device-for-media-stream --use-fake-ui-for-media-stream`）端到端验证登录建房、聊天、标题封面、权限边界、浏览器 P2P 真实出画、模式 A 自动切 `live777` SFU 与防抖回切、以及 OBS WHIP 推流与刷页保房主全链路；
  - 失败时自动收集并上传 Playwright trace/截图、以及 `strealome` / `live777` 服务日志作为 CI Artifact；
  - 支持本地一键运行（自动拉起临时 `strealome` + 临时 SQLite DB，端口随机免冲突）。
- **阿里云 ACR 镜像自动发布**：
  - 基于用户已配置的 GitHub Secrets：`ALIYUN_ACR_USERNAME`、`ALIYUN_ACR_PASSWORD`、`ALIYUN_ACR_ADDR_PREFIX`（`registry.cn-beijing.aliyuncs.com/chat-alone`）、`STREALOME_2_ALIYUN_ACR_REPO_NAME`（`strealome2`）；
  - **PR 触发**：仅在 `rust-test` + `e2e` 全绿后执行 `docker build` 验证镜像可构建（`push: false`）；
  - **合入 `main` 触发**：构建并推送 `latest` 与 `sha-<short>` 标签到 ACR；
  - **打 `v*` Tag 触发**：构建并推送 `<tag>`（如 `v1.0.0`）与 `sha-<short>` 标签到 ACR；
  - 同步增强 `deploy/docker-compose.yml` 与 `deploy/.env.example`，支持通过可选 `STREALOME_IMAGE` 环境变量在生产机房直接拉取 ACR 镜像（未设置时仍保留本地 `build: ..` 兼容）。

### 2.2 非目标（Non-Goals）
- 不做自动 CD（不在 GitHub Actions 中通过 SSH 登录美西机房重启容器）。
- 不为 `frontend/` 引入 Node/Bun 打包链（`e2e/` 仅服务自动化测试）。
- 不在 CI 中跑公网跨国 NAT 穿透或 STUN 连通性测试（CI 均在 Runner 本机回环网络运行，避免依赖外部公网 STUN 抖动）。
- 不在 CI 中强制安装 OBS Studio 或 FFmpeg（OBS WHIP 推流端通过独立 Playwright 页面的真实 `RTCPeerConnection` + 合成视频轨直接向 `/rtc/whip/{room}` 发标准 RFC 9725 WHIP 推流）。

### 2.3 反目标（Anti-Goals）
- 测试用例仅断言 DOM 文本或 HTTP 200 而不校验真实 `<video>` 帧解码（`videoWidth > 0`、`readyState >= 2` / `framesDecoded > 0`）。
- CI 任一测试未通过或 E2E 被跳过却仍然推送镜像到阿里云 ACR。
- E2E 依赖固定公网 STUN 节点或外部 CDN `load` 事件导致 CI 偶发超时（页面导航应使用 `domcontentloaded`，`e2e` 启动 `strealome` 时传 `--stun-urls ""` 走本机 Host Candidate 确保确定性）。
- 将 `e2e/node_modules` 或测试报告打进 Docker 构建上下文。

---

## 3. 约束条件（Constraints）

- **GitHub Actions 运行环境**：`ubuntu-latest`（自带 Docker、支持 `network_mode: host` 与 Playwright Chromium 系统依赖安装）。
- **Secrets 约束**：
  - `ALIYUN_ACR_ADDR_PREFIX` = `registry.cn-beijing.aliyuncs.com/chat-alone`
  - `STREALOME_2_ALIYUN_ACR_REPO_NAME` = `strealome2`
  - `ALIYUN_ACR_USERNAME`、`ALIYUN_ACR_PASSWORD`
  - 工作流中自动从 `ALIYUN_ACR_ADDR_PREFIX` 截取主机名（`${PREFIX%%/*}` → `registry.cn-beijing.aliyuncs.com`）用于 `docker/login-action`，并对完整仓库名执行防御性转小写（`tr '[:upper:]' '[:lower:]'`），防止误配大写触发 OCI 校验报错。
- **浏览器安全上下文约束**：Chromium 将 `http://127.0.0.1:<port>` 视为 Secure Context（`window.isSecureContext === true`），因此 `getUserMedia`、`RTCPeerConnection`、`AudioContext` 及 `HttpOnly; SameSite=Strict` Cookie 均可无证书直接工作。
- **无头环境 `getDisplayMedia` 约束**：纯无头 Linux Chromium 下 `getUserMedia` 可由 `--use-fake-device-for-media-stream --use-fake-ui-for-media-stream` 原生输出真实动态音视频轨；而 `getDisplayMedia` 无真实桌面合成器时可能报错。因此在 E2E 中：
  - 摄像头开播链路 **100% 走 Chromium 原生 `getUserMedia` 假设备**（零 stub）；
  - 屏幕共享与播中 `replaceTrack` 切换链路在无头测试中通过 Playwright `addInitScript` 为 `getDisplayMedia` 提供基于 `<canvas>.captureStream(30)` + `AudioContext` 振荡器的真实 `MediaStream`（仍由 Chromium 真实编码并通过真实 WebRTC ICE/RTP 传输到对端与 `live777`）[设计决策]。
- **本地与 CI 兼容**：CI 运行在 GitHub Actions `ubuntu-latest`（自带 Node.js、Docker 与系统包安装能力），`@playwright/test` 开箱即用；本地运行完整 `@playwright/test` 套件需具备 Bun + Node.js（及 Chromium 系统依赖，在 `e2e/README.md` 或注释中明确说明），而 `bun install` 与 TypeScript 类型检查（`bun run typecheck`）仅靠 Bun 即可在当前开发机直接验证；本地未启动 `live777` 时可通过 `E2E_REQUIRE_LIVEION=0` 仅跳过依赖 `live777` 的 SFU/OBS 用例，而 CI 中强制 `E2E_REQUIRE_LIVEION=1`（`live777` 不可达直接失败，绝不静默跳过）[设计决策]。

---

## 4. 方案比选（Approaches）

| 方案 | 核心机制 | 优点 | 代价 / 权衡 |
| :--- | :--- | :--- | :--- |
| **方案 A（已选定）** | **`e2e/` 独立 Bun + TypeScript + Playwright** + 真实 `live777-server` 容器 + 全新 `.github/workflows/ci.yml` | Playwright 在 TS/Bun 下是一等公民，安装极快；浏览器内 `getStats()`/WebRTC 检测有完整类型提示；直接用原生 `RTCPeerConnection` 模拟 OBS WHIP 免装 FFmpeg；与 75 项 Rust 后端测试零重复 | 新增 `e2e/package.json` 与 `e2e/bun.lock`（完全隔离于 `frontend/` 与生产镜像） |
| 方案 B | Python `uv` + `pytest-playwright` + 真实 `live777-server` 容器 | 无 `node_modules`，`pytest` fixture 管理进程顺手 | `page.evaluate(...)` 注入 WebRTC/OBS 逻辑为内嵌 JS 字符串，缺少类型提示，Playwright 生态迭代慢于 TS 版 |
| 方案 C | 高速纯 HTTP/WS 协议脚本 + 极简 Playwright 烟雾测试 | 非浏览器用例快 | 与 Rust 已有 75 项测试大量重复，对前端 9 模块真实 DOM 与 WebRTC 互通覆盖不足 |

用户确认采用 **方案 A**。

---

## 5. 详细系统设计

### 5.1 GitHub Actions 流水线设计（`.github/workflows/ci.yml`）

删除旧 `.github/workflows/ci-cd.yml`，新建 `.github/workflows/ci.yml`：

- **触发条件**：
  - `push`: `branches: ["main"]`, `tags: ["v*"]`
  - `pull_request`: `branches: ["main"]`
  - `workflow_dispatch`: 暴露显式布尔输入 `push_image`（默认 `false`），手动触发默认只跑全套 CI + 镜像构建校验，勾选 `push_image: true` 时可按当前分支/Tag 补推镜像到 ACR（无需空提交）[设计决策]
- **并发防重复**：`concurrency: { group: "${{ github.workflow }}-${{ github.ref }}", cancel-in-progress: "${{ github.event_name == 'pull_request' }}" }`（PR 新提交自动取消旧跑，避免 `main`/Tag 发布被中途取消）[设计决策]。

#### Job 1：`rust-test`
1. `actions/checkout@v4`
2. `dtolnay/rust-toolchain@stable`
3. `Swatinem/rust-cache@v2`
4. `cargo check --all-targets`
5. `cargo test`（跑全量 75 项测试，含 `stress_tests`、`media_http_api`、`rtc_proxy`、`frontend_assets`）
6. `cargo build --bin strealome`（构建 debug 二进制，避免 `e2e` Job 重复编译 Rust）
7. `actions/upload-artifact@v4` 上传 `target/debug/strealome`（`retention-days: 1`）[设计决策]

#### Job 2：`e2e`（`needs: [rust-test]`）
1. `actions/checkout@v4`
2. `actions/download-artifact@v4` 下载 `strealome` 二进制到 `target/debug/strealome` 并 `chmod +x`
3. 启动真实 `live777-server` 容器（与 `deploy/docker-compose.yml` 保持同一固定镜像版本 `ghcr.io/binbat/live777-server:0.10.2`；若实施阶段发现上游 GHCR tag 或入口参数有变更，`e2e/live777.ci.toml`、`deploy/live777.toml` 与 `deploy/docker-compose.yml` 同步联动更新）[设计决策]：
   - `docker run -d --name live777-e2e --network host -v "$PWD/e2e/live777.ci.toml:/etc/live777/live777.toml:ro" ghcr.io/binbat/live777-server:0.10.2 live777 -c /etc/live777/live777.toml`
   - 轮询健康检查：`GET http://127.0.0.1:7777/api/streams`（无尾斜杠，带 `Authorization: Bearer ci-liveion-secret`）直到返回 `200`（超时 30s，失败时打印 `docker logs live777-e2e` 并退出）
4. `oven-sh/setup-bun@v2`（固定 Bun 1.x）
5. `bun install --frozen-lockfile`（工作目录 `e2e/`）
6. 安装并缓存 Playwright Chromium 浏览器（`bunx playwright install --with-deps chromium`）
7. 执行 `E2E_REQUIRE_LIVEION=1 E2E_STREALOME_BIN="$PWD/target/debug/strealome" E2E_LIVEION_URL="http://127.0.0.1:7777" E2E_LIVEION_SECRET="ci-liveion-secret" bun run test`
8. `if: always()` 清理步骤：收集 `docker logs live777-e2e` 与 `strealome` 日志，停止并删除容器；`if: failure()` 上传 Playwright HTML 报告、trace/截图及服务日志 Artifact（`retention-days: 7`）。

#### Job 3：`docker-acr`（`needs: [rust-test, e2e]`）
1. `actions/checkout@v4`
2. `docker/setup-buildx-action@v3`
3. 解析镜像名与标签（Shell step）：
   - 读取 `secrets.ALIYUN_ACR_ADDR_PREFIX` 与 `secrets.STREALOME_2_ALIYUN_ACR_REPO_NAME`；
   - 计算 `PUSH_ENABLED`: 当（`github.event_name == 'push'` 且（`github.ref == 'refs/heads/main'` 或 `startsWith(github.ref, 'refs/tags/v')`））**或**（`github.event_name == 'workflow_dispatch'` 且 `inputs.push_image == true`）且四个 ACR Secrets 非空时为 `true`，PR 上固定 `false`；
   - 提取 `REGISTRY_HOST="${PREFIX%%/*}"`，拼接并转小写得到 `IMAGE_NAME`（`registry.cn-beijing.aliyuncs.com/chat-alone/strealome2`）；
   - 生成标签列表：
     - `main` 推送（或 `workflow_dispatch` 且 `push_image == true`）：`latest` + `sha-${GITHUB_SHA::7}`
     - `v*` Tag 推送：`${GITHUB_REF_NAME}`（如 `v1.0.0`）+ `sha-${GITHUB_SHA::7}`
     - PR 或仅校验构建：`strealome2:pr-check`（`push: false`）
4. 当 `PUSH_ENABLED == 'true'` 时执行 `docker/login-action@v3`（`registry: ${{ steps.meta.outputs.registry_host }}`, `username: ${{ secrets.ALIYUN_ACR_USERNAME }}`, `password: ${{ secrets.ALIYUN_ACR_PASSWORD }}`）
5. `docker/build-push-action@v6`：
   - `context: .`、`file: ./Dockerfile`、`platforms: linux/amd64` [设计决策：美西 VPS 为标准 x86_64 Linux，单平台构建速度快无需 QEMU 模拟]
   - `push: ${{ steps.meta.outputs.push_enabled }}`
   - `cache-from: type=gha`、`cache-to: type=gha,mode=max`（利用 GitHub Actions 缓存加速 Rust Docker 构建）

### 5.2 `e2e/` 目录结构与测试 Harness 设计

```text
e2e/
├── package.json                  # scripts: test / test:headed / test:core; deps: @playwright/test, typescript
├── bun.lock                      # 锁定依赖版本
├── tsconfig.json                 # 严格 TS 配置
├── playwright.config.ts          # Chromium fake-device flags、workers: 1（串行防媒体/端口干扰）、trace on-first-retry
├── live777.ci.toml               # CI 专用 liveion 配置（127.0.0.1:7777、本机 UDP/TCP mux 3478、tokens = ["ci-liveion-secret"]）
├── helpers/
│   ├── server.ts                 # 自动启动/健康检查/回收 strealome 子进程（随机空闲端口、临时 SQLite DB、自定义 room-release-secs=3、日志落盘）
│   ├── fixtures.ts               # Playwright fixtures（多用户注册登录并产出独立 BrowserContext + Page、页面 console/pageerror 断言守卫）
│   ├── media.ts                  # 无头 getDisplayMedia Canvas+AudioContext 真实流注入辅助、视频解码帧校验 waitForVideoPlaying()、OBS WHIP 客户端模拟器
│   └── liveion.ts                # 检测 liveion 是否可达（E2E_REQUIRE_LIVEION=1 时不可达直接报错）
└── tests/
    ├── 01-auth-room-chat.spec.ts
    ├── 02-browser-p2p.spec.ts
    ├── 03-hybrid-sfu-live777.spec.ts
    └── 04-obs-whip.spec.ts
```

#### 测试 Harness 关键机制
- **`strealome` 子进程隔离**：每个测试文件（或全局 setup，推荐使用 Playwright `globalSetup` 或每文件独立实例以保证状态隔离，优先采用每 `test` / `describe` 可控或全局单实例 + 每用例独立注册随机用户名与独立新建房间，避免重复启动开销）[设计决策]：
  - 监听随机空闲端口 `127.0.0.1:<free_port>`；
  - 使用临时目录 SQLite DB（`--db-path /tmp/strealome-e2e-<id>/sqlite.db`），退出后自动清理；
  - `--jwt-secret e2e-test-secret-key`、`--stun-urls ""`（本地回环免外网 STUN 抖动）、`--room-release-secs 3`（可快速验证空房回收行为）、`--liveion-url` & `--liveion-secret` 来自环境；
  - 进程 stdout/stderr 同步写入 `e2e/test-results/strealome.log` 方便 CI 失败上传排查。
- **零未捕获前端异常守卫**：`fixtures.ts` 为每个创建的 `Page` 监听 `pageerror`，用例结束时若出现未捕获 JS 运行时异常直接判失败（防止 ES Module 导入或 DOM 逻辑静默报错）。
- **真实视频播放校验辅助 `waitForVideoPlaying(page, videoSelector)`**：
  - 轮询断言 `<video>` 满足 `srcObject instanceof MediaStream`、`videoWidth > 0 && videoHeight > 0`、`readyState >= 2`，并检查 `getVideoPlaybackQuality()?.totalVideoFrames`（或 `currentTime`）在短时间内真实增长，确保不是静止假画面或黑屏。

#### 4 组核心 E2E 用例矩阵

1. **`01-auth-room-chat.spec.ts`**（不依赖 `live777`）
   - 注册两个新用户（房主 Alice、观众 Bob）并登录，验证 Cookie 会话有效；
   - Alice 创建房间并在主页看到房间卡片（「未开播」徽标 + 「进入房间」按钮）；
   - Alice 与 Bob 同时进入房间：校验在线人数同步为 `2`、互相发送聊天消息实时可见、在线用户列表正确渲染；
   - Alice 在开播面板修改直播标题 → 房内顶栏标题实时同步给 Bob；上传合法 PNG 封面 → `GET /room/{id}/cover` 返回 `200` + `nosniff`、主页卡片展示封面图与「未开播」态 → 清除封面后消失；
   - 权限边界：Bob 页面不展示房主开播/转移控件，直接 `fetch('/room/transfer')` / `PUT /room/{id}/cover` / `GET /room/{id}/obs-credentials` 均返回 `403`；
   - Alice 转移房主给 Bob → 聊天栏正确显示 `"Alice 已将直播间所有权转移给 Bob。"`（校验无原房主名字错乱回归），Bob 立即获得房主开播按钮、Alice 失去房主按钮。

2. **`02-browser-p2p.spec.ts`**（不依赖 `live777`）
   - Alice 进房，打开开播面板切换到「摄像头」（使用 Chromium 原生 fake camera/mic）→ 校验 `#previewVideo` 真实播放预览帧且不发任何推流请求 → 点击关闭弹窗 → 校验所有预览轨道均进入 `readyState === 'ended'`（无红点设备泄漏）；
   - Alice 再次打开面板选择「屏幕 / 窗口」（注入 Canvas+Audio 真实 `getDisplayMedia` 流），开启预览 → 点击「截取此帧作封面」验证封面上传成功 → 点击正式开播（保持默认智能 P2P 模式，阈值 3）；
   - Bob 进房观看：
     - 校验 Alice 端走本地静音预览（`#streamVideo` 静音且出画，网络层零 `/rtc/whep/` 请求）；
     - 校验 Bob 端走 **P2P 直连**（状态胶囊显示 `P2P`，`<video>` 真实收到帧增长）；
     - 校验主页卡片此时对房主/观众显示真实「直播中」状态；
   - Alice 在播中底部控制栏点击「无缝切换画面」与拖动热调码率、切麦克风静音 → Bob 端画面持续播放不断流；
   - Alice 点击「结束直播」→ 双方回到离线态、主页恢复「未开播」。

3. **`03-hybrid-sfu-live777.spec.ts`**（依赖真实 `live777-server` 容器）
   - Alice 开播并将高级设置中「P2P 观众人数阈值」调为 `1`（智能混合模式）；
   - Bob（第 1 位观众）进房 → 校验当前为 `P2P` 且 Bob 真实出画；
   - Charlie（第 2 位观众）进房（`viewer_count = 2 > 1`）→ 自动触发 Make-Before-Break 切换至真实 `live777` SFU：
     - 校验 Alice 发起了 `POST /rtc/whip/{room}` 返回 `201`，且 Bob 与 Charlie 均通过 `POST /rtc/whep/{room}` 收到 `201`；
     - 校验状态胶囊更新为 `SFU` 且 Bob、Charlie 均真实持续出画（`videoWidth > 0` 且帧数增长）；
   - Charlie 离开房间（观众数回落至 `1 <= 1`）→ 等待真实 15 秒防抖窗口（超时设为 25s）→ 校验自动回切回 `P2P` 且 Bob 持续出画无中断；
   - Alice 结束直播 → 清理完成。

4. **`04-obs-whip.spec.ts`**（依赖真实 `live777-server` 容器）
   - Alice 打开开播面板切到「OBS / 外部推流」选项卡获取 `whip_url` 与 `bearer_token`；
   - 使用独立浏览器页面作为 **OBS WHIP 模拟器**（带 Canvas 合成视频轨的原生 `RTCPeerConnection`，带 `Authorization: Bearer <token>` 向 `/rtc/whip/{room}` 发真实 WHIP 推流到 `live777`）；
   - Bob 进房 → 自动走 WHEP 真实收到 OBS 视频帧；
   - 校验 Alice 页面呈现 **OBS 房主默认态**：展示 `#obsStageCard`（网络层零自动 `/rtc/whep/` 请求）→ 点击「开启静音预览」后发起 `/rtc/whep/` 并真实静音出画 → 再次点击关闭预览恢复零下行状态卡；
   - **OBS 刷页/关页保房主验证**：Alice 关闭浏览器标签页（WS 断开）→ 等待超过 `--room-release-secs`（3 秒）→ 校验 Bob 端画面持续播放不断流，且 `/room/detail` 中 `host_id` 仍为 Alice；
   - Alice 重新打开房间页面 → 仍保持房主身份，打开 OBS 选项卡点击「重置 Token」→ 校验原 OBS 推流被后端强踢、Bob 收到停播进入离线态，且旧 Bearer Token 重连 `/rtc/whip/{room}` 返回 `401`/`403`。

### 5.3 部署与构建上下文协同

- **`.gitignore`**：新增忽略 `e2e/node_modules/`、`e2e/test-results/`、`e2e/playwright-report/`。
- **`.dockerignore`**：新增排除 `e2e/`、`.github/`、`docs/`，确保 `docker build` 零测试依赖污染。
- **`deploy/docker-compose.yml` & `deploy/.env.example`**：为 `strealome` 服务增加可选 `image: ${STREALOME_IMAGE:-strealome:local}`（仍保留 `build: ..`），生产机房在 `.env` 配好 `STREALOME_IMAGE=registry.cn-beijing.aliyuncs.com/chat-alone/strealome2:latest` 即可 `docker compose pull strealome && docker compose up -d strealome`，本地调试不配则继续 `docker compose up --build` [设计决策]。

---

## 6. 留给实现者决定的细节（Left to the Builder）

- `e2e/helpers/` 内具体 helper 函数拆分、超时常量调优（如 WebRTC 建连超时 15s、回切超时 25s）及 Playwright reporter 配置；
- GitHub Actions 中 Playwright 浏览器缓存键（基于 `e2e/bun.lock` 哈希）的具体写法；
- `e2e/live777.ci.toml` 中精确的本机 ICE 绑定端口（例如 `udp://127.0.0.1:3478` + `tcp://127.0.0.1:3478` 或 `0.0.0.0:3478`，以 `live777-server:0.10.2` 在 `ubuntu-latest` host 网络下可通为准）；
- 测试内生成最小合法 PNG 封面的字节常量构造方式。
