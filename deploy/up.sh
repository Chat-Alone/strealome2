#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "${SCRIPT_DIR}"

WITH_CADDY=0
LOCAL_BUILD=0
NO_PULL=0

usage() {
  cat <<'EOF'
Usage: ./up.sh [--with-caddy] [--build] [--no-pull]

Validates .env, renders live777.runtime.toml from live777.toml + .env,
pulls container images (unless --no-pull or --build), starts live777 + strealome
(plus bundled Caddy if --with-caddy), and waits for loopback health checks.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --with-caddy)
      WITH_CADDY=1
      shift
      ;;
    --build)
      LOCAL_BUILD=1
      shift
      ;;
    --no-pull)
      NO_PULL=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "ERROR: Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

ENV_FILE="${SCRIPT_DIR}/.env"
if [[ ! -f "${ENV_FILE}" ]]; then
  echo "ERROR: ${ENV_FILE} not found. Run: cp .env.example .env && \$EDITOR .env" >&2
  exit 1
fi

# Validate .env and extract non-secret operational settings safely via Python
PARSED_ENV="$(
python3 - "${ENV_FILE}" "${WITH_CADDY}" "${LOCAL_BUILD}" <<'PY'
import shlex
import sys

env_path = sys.argv[1]
with_caddy = sys.argv[2] == "1"
local_build = sys.argv[3] == "1"

env: dict[str, str] = {}
with open(env_path, "r", encoding="utf-8") as fh:
    for raw_line in fh:
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[len("export "):].lstrip()
        if "=" not in line:
            continue
        k, v = line.split("=", 1)
        k = k.strip()
        v = v.strip()
        if len(v) >= 2 and v[0] == v[-1] and v[0] in ("'", '"'):
            v = v[1:-1]
        env[k] = v

errors = []
jwt_secret = env.get("JWT_SECRET", "").strip()
if not jwt_secret or "CHANGE_ME" in jwt_secret:
    errors.append("JWT_SECRET must be set to a real secret (not empty or CHANGE_ME).")

liveion_secret = env.get("LIVEION_SECRET", "").strip()
if "CHANGE_ME" in liveion_secret:
    errors.append("LIVEION_SECRET still contains a CHANGE_ME placeholder.")

strealome_image = env.get("STREALOME_IMAGE", "").strip()
if not local_build:
    if not strealome_image or "CHANGE_ME" in strealome_image:
        errors.append(
            "STREALOME_IMAGE must be set to a valid prebuilt image in .env "
            "(or pass --build when running from a git checkout)."
        )

domain = env.get("DOMAIN", "").strip()
if with_caddy and (not domain or domain == "stream.example.com" or "CHANGE_ME" in domain):
    errors.append("DOMAIN must be set to your real domain when using --with-caddy.")

if errors:
    for e in errors:
        print(f"ERROR: {e}", file=sys.stderr)
    sys.exit(1)

bind_addr = env.get("BIND_ADDR", "127.0.0.1:56657").strip() or "127.0.0.1:56657"
if bind_addr.startswith("0.0.0.0:"):
    health_bind = "127.0.0.1:" + bind_addr.split(":", 1)[1]
elif bind_addr.startswith("[::]:"):
    health_bind = "127.0.0.1:" + bind_addr[len("[::]:"):]
else:
    health_bind = bind_addr

liveion_url = (env.get("LIVEION_INTERNAL_URL", "http://127.0.0.1:7777").strip() or "http://127.0.0.1:7777").rstrip("/")
live777_cfg = env.get("LIVE777_CONFIG_FILE", "./live777.runtime.toml").strip() or "./live777.runtime.toml"

print(f"STREALOME_IMAGE_VAL={shlex.quote(strealome_image)}")
print(f"HEALTH_BIND={shlex.quote(health_bind)}")
print(f"LIVEION_URL={shlex.quote(liveion_url)}")
print(f"LIVE777_CONFIG_FILE_VAL={shlex.quote(live777_cfg)}")
print(f"HAS_LIVEION_SECRET={'1' if liveion_secret else '0'}")
PY
)"
eval "${PARSED_ENV}"

export LIVE777_CONFIG_FILE="${LIVE777_CONFIG_FILE_VAL}"
"${SCRIPT_DIR}/render-live777.sh"

mkdir -p "${SCRIPT_DIR}/data"
if [[ -f "${SCRIPT_DIR}/data/sqlite.db" ]]; then
  python3 - "${SCRIPT_DIR}/data/sqlite.db" <<'PY'
import sqlite3, sys, urllib.parse
p = sys.argv[1]
con = sqlite3.connect("file:" + urllib.parse.quote(p) + "?mode=ro", uri=True)
try:
    cnt = con.execute("SELECT COUNT(*) FROM users").fetchone()[0]
    print(f"Database ready: {p} ({cnt} users)")
finally:
    con.close()
PY
else
  echo "Database note: ${SCRIPT_DIR}/data/sqlite.db does not exist yet (Strealome will initialize a new DB)."
fi

COMPOSE_ARGS=(-f "${SCRIPT_DIR}/docker-compose.yml")
if [[ "${LOCAL_BUILD}" -eq 1 ]]; then
  if [[ ! -f "${SCRIPT_DIR}/../Dockerfile" || ! -f "${SCRIPT_DIR}/docker-compose.build.yml" ]]; then
    echo "ERROR: --build requires running from a git checkout containing ../Dockerfile and deploy/docker-compose.build.yml" >&2
    exit 1
  fi
  COMPOSE_ARGS+=(-f "${SCRIPT_DIR}/docker-compose.build.yml")
fi

if [[ "${WITH_CADDY}" -eq 1 ]]; then
  COMPOSE_ARGS+=(--profile bundled-caddy)
fi

if [[ "${LOCAL_BUILD}" -eq 1 ]]; then
  echo "Building and starting containers..."
  docker compose "${COMPOSE_ARGS[@]}" up -d --build
else
  if [[ "${NO_PULL}" -eq 0 ]]; then
    echo "Pulling container images..."
    if ! docker compose "${COMPOSE_ARGS[@]}" pull; then
      if [[ ! -f "${HOME}/.docker/config.json" && -n "${STREALOME_IMAGE_VAL}" ]]; then
        REG_HOST="${STREALOME_IMAGE_VAL%%/*}"
        echo "TIP: No ~/.docker/config.json found for user '$(whoami)'. If you ran 'sudo docker login ${REG_HOST}', either run 'docker login ${REG_HOST}' without sudo or run 'sudo ./up.sh'." >&2
      fi
      exit 1
    fi
  fi
  echo "Starting containers..."
  docker compose "${COMPOSE_ARGS[@]}" up -d --no-build
fi

echo "Waiting for live777 (${LIVEION_URL}/api/streams/)..."
LIVE777_OK=0
for _ in $(seq 1 30); do
  if python3 - "${ENV_FILE}" "${LIVEION_URL}/api/streams/" <<'PY'
import sys, urllib.request
env_path, url = sys.argv[1:3]
secret = ""
with open(env_path, "r", encoding="utf-8") as fh:
    for raw in fh:
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        if line.startswith("export "):
            line = line[len("export "):].lstrip()
        k, v = line.split("=", 1)
        if k.strip() == "LIVEION_SECRET":
            v = v.strip()
            if len(v) >= 2 and v[0] == v[-1] and v[0] in ("'", '"'):
                v = v[1:-1]
            secret = v
req = urllib.request.Request(url)
if secret:
    req.add_header("Authorization", f"Bearer {secret}")
try:
    with urllib.request.urlopen(req, timeout=2) as resp:
        sys.exit(0 if 200 <= resp.status < 300 else 1)
except Exception:
    sys.exit(1)
PY
  then
    LIVE777_OK=1
    break
  fi
  sleep 1
done

if [[ "${LIVE777_OK}" -ne 1 ]]; then
  echo "ERROR: live777 failed health check at ${LIVEION_URL}/api/streams/" >&2
  docker compose "${COMPOSE_ARGS[@]}" ps -a >&2 || true
  docker compose "${COMPOSE_ARGS[@]}" logs --tail=40 live777 >&2 || true
  exit 1
fi
echo "live777 is healthy."

echo "Waiting for strealome (http://${HEALTH_BIND}/)..."
APP_OK=0
for _ in $(seq 1 30); do
  if curl -fsS --max-time 2 "http://${HEALTH_BIND}/" >/dev/null 2>&1; then
    APP_OK=1
    break
  fi
  sleep 1
done

if [[ "${APP_OK}" -ne 1 ]]; then
  echo "ERROR: strealome failed health check at http://${HEALTH_BIND}/" >&2
  docker compose "${COMPOSE_ARGS[@]}" ps -a >&2 || true
  docker compose "${COMPOSE_ARGS[@]}" logs --tail=40 strealome >&2 || true
  exit 1
fi
echo "strealome is healthy."

docker compose "${COMPOSE_ARGS[@]}" ps
echo "Deployment is up. View logs with: ./logs.sh"
