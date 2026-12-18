#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
ENV_FILE="${ENV_FILE:-${SCRIPT_DIR}/.env}"
BACKUP_DIR="${1:-${SCRIPT_DIR}/data/backups}"

python3 - "${SCRIPT_DIR}" "${ENV_FILE}" "${BACKUP_DIR}" <<'PY'
import datetime
import os
import sqlite3
import sys
import urllib.parse

script_dir, env_path, backup_dir = sys.argv[1:4]

db_rel = "res/sqlite.db"
if os.path.isfile(env_path):
    with open(env_path, "r", encoding="utf-8") as fh:
        for raw_line in fh:
            line = raw_line.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            if line.startswith("export "):
                line = line[len("export "):].lstrip()
            k, v = line.split("=", 1)
            if k.strip() == "DB_PATH":
                v = v.strip()
                if len(v) >= 2 and v[0] == v[-1] and v[0] in ("'", '"'):
                    v = v[1:-1]
                if v:
                    db_rel = v

# Map container DB_PATH (res/...) to host bind mount (./data/...)
if db_rel.startswith("/usr/local/bin/res/"):
    host_db = os.path.join(script_dir, "data", db_rel[len("/usr/local/bin/res/"):])
elif db_rel.startswith("res/"):
    host_db = os.path.join(script_dir, "data", db_rel[len("res/"):])
elif os.path.isabs(db_rel):
    host_db = db_rel
else:
    host_db = os.path.join(script_dir, db_rel)

if not os.path.isfile(host_db):
    print(f"No SQLite database found at {host_db}; skipping backup.")
    sys.exit(0)

os.makedirs(backup_dir, exist_ok=True)
stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
bak_path = os.path.join(backup_dir, f"sqlite-{stamp}.db")

uri = "file:" + urllib.parse.quote(os.path.abspath(host_db)) + "?mode=ro"
src_con = sqlite3.connect(uri, uri=True)
dst_con = sqlite3.connect(bak_path)
try:
    src_con.backup(dst_con)
    integrity = dst_con.execute("PRAGMA integrity_check").fetchone()[0]
    if integrity != "ok":
        sys.exit(f"ERROR: Backup failed integrity_check: {integrity}")
    users = dst_con.execute("SELECT COUNT(*) FROM users").fetchone()[0]
finally:
    dst_con.close()
    src_con.close()

os.chmod(bak_path, 0o600)
print(f"Created SQLite backup: {bak_path} (integrity_check=ok, users={users} rows)")
PY
