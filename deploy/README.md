# Strealome Deployment Guide

This directory contains the Docker Compose stack, `live777` SFU configuration template, and helper scripts for deploying Strealome 2 (`live777` + `strealome`, plus an optional bundled Caddy container).

## Files

- `docker-compose.yml`: Production Compose stack (`live777` + `strealome` by default; `caddy` is under the `bundled-caddy` profile so hosts already running Caddy/Nginx avoid port 80/443 conflicts).
- `docker-compose.build.yml`: Optional Compose override for building the Strealome image locally from a git checkout.
- `.env.example`: Environment configuration template (copy to `.env`).
- `live777.toml`: `live777 v0.10.2` configuration template.
- `Caddyfile`: Reference reverse proxy config (`flush_interval -1` for low-latency SSE/streaming).
- `render-live777.sh`: Generates `live777.runtime.toml` (`chmod 600`) synced with `LIVEION_SECRET` (and optional `LIVE777_ICE_UDP_ADDRS`) from `.env`.
- `migrate-db.sh`: Safely migrates a legacy Strealome `sqlite.db` using SQLite's online backup API + integrity/schema verification.
- `backup-db.sh`: Creates a timestamped online backup in `./data/backups/`.
- `up.sh`: Validates `.env`, renders `live777.runtime.toml`, pulls images, starts containers, and runs loopback health checks.
- `update.sh`: Backs up `sqlite.db`, pulls the latest images, and restarts the stack cleanly.
- `down.sh` / `logs.sh`: Stop containers or stream logs.

## Quick Start (Host Caddy / Prebuilt ACR Image)

1. Copy `.env.example` to `.env` and fill in `STREALOME_IMAGE`, `DOMAIN`, `JWT_SECRET`, and `LIVEION_SECRET` (also set `LIVE777_CONFIG_FILE=./live777.runtime.toml` if you plan to run raw `docker compose` commands).
2. Authenticate Docker to your registry if the image is private:
   ```bash
   docker login registry.cn-beijing.aliyuncs.com
   ```
3. (Optional) Migrate an existing Strealome 1 SQLite database:
   ```bash
   ./migrate-db.sh ~/strealome/res/sqlite.db ./data/sqlite.db
   ```
4. Start and health-check the stack:
   ```bash
   ./up.sh
   ```
   On a standalone host without a host reverse proxy, pass `./up.sh --with-caddy`.

## Host Reverse Proxy & Firewall Requirements

- **Reverse proxy (e.g. host Caddy)**: proxy the entire site (including `/rtc/v1/*`, `/ws/*`, `/api/*`) to `127.0.0.1:56657` with response buffering disabled (`flush_interval -1`). Remove any legacy SRS `/rtc/v1/* -> localhost:1985` routes.
- **Firewall**:
  - Allow `80/tcp`, `443/tcp`, `443/udp` (Caddy).
  - Allow ephemeral UDP ports for `live777 v0.10.2` WebRTC ICE UDP media (`32768:60999/udp`, matching `net.ipv4.ip_local_port_range`).
  - Keep `56657/tcp` and `7777/tcp` closed externally (both bind `127.0.0.1`).

## Routine Operations

- Rolling update to latest CI image (auto-backs up SQLite first): `./update.sh`
- Follow logs: `./logs.sh` or `./logs.sh strealome` / `./logs.sh live777`
- Manual SQLite hot backup: `./backup-db.sh`
- Stop services: `./down.sh`
