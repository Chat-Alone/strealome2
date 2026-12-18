# Strealome End-to-End Tests

Playwright end-to-end test suite for Strealome (auth, rooms, chat, browser P2P WebRTC, live777 SFU auto-upgrade/fallback, and simulated OBS WHIP ingest).

## Prerequisites

1. **Bun** (package manager & script runner) and **Node.js** (required by Playwright's test runner).
2. **Rust toolchain** to build the `strealome` server binary (`cargo build --bin strealome`), or set `E2E_STREALOME_BIN` to an existing binary path.
3. **Playwright Chromium browser**:
   ```bash
   cd e2e
   bun install
   bunx playwright install chromium
   ```
4. **Optional `live777` / `liveion` SFU** (required for SFU auto-upgrade & OBS WHIP specs; skipped cleanly when unreachable unless `E2E_REQUIRE_LIVEION=1`):
   ```bash
   # Run from e2e/
   docker run --rm --network host \
     -v "$(pwd)/live777.ci.toml:/etc/live777/live777.toml:ro" \
     ghcr.io/binbat/live777-server:0.10.2 live777 -c /etc/live777/live777.toml
   ```

## Commands

Run from `e2e/`:

- TypeScript check:
  ```bash
  bun run typecheck
  ```
- Core suite (auth/room/chat + browser P2P, no `live777` required):
  ```bash
  bun run test:core
  ```
- Full E2E suite (runs SFU/OBS specs when `live777` is reachable):
  ```bash
  bun run test
  ```
- Headed browser debugging:
  ```bash
  bun run test:headed
  ```

## Environment Variables

- `E2E_STREALOME_BIN`: Override path to the `strealome` executable (defaults to `target/debug/strealome`).
- `E2E_LIVEION_URL`: Override `liveion` URL (defaults to `http://127.0.0.1:7777`).
- `E2E_LIVEION_SECRET`: Override `liveion` bearer token (defaults to `ci-liveion-secret`).
- `E2E_REQUIRE_LIVEION`: Set to `1` to fail instead of skipping when `liveion` is unreachable.
