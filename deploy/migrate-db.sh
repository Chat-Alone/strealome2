#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
FORCE=0

usage() {
  cat <<'EOF'
Usage: ./migrate-db.sh [--force] <source_sqlite_db> [dest_sqlite_db]

Safely copies a legacy Strealome SQLite database using SQLite's online backup API,
verifies schema compatibility and integrity, and leaves the source file untouched.

Options:
  --force   Overwrite an existing destination DB (backs up the existing destination first)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --force)
      FORCE=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      break
      ;;
    -*)
      echo "ERROR: Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
    *)
      break
      ;;
  esac
done

if [[ $# -lt 1 || $# -gt 2 ]]; then
  usage >&2
  exit 1
fi

SRC_DB="$1"
DST_DB="${2:-${SCRIPT_DIR}/data/sqlite.db}"

python3 - "${SRC_DB}" "${DST_DB}" "${FORCE}" <<'PY'
import datetime
import os
import sqlite3
import sys
import tempfile
import urllib.parse

src_path = os.path.abspath(os.path.expanduser(sys.argv[1]))
dst_path = os.path.abspath(os.path.expanduser(sys.argv[2]))
force = sys.argv[3] == "1"

if not os.path.isfile(src_path):
    sys.exit(f"ERROR: Source SQLite DB not found: {src_path}")

if os.path.exists(dst_path) and os.path.samefile(src_path, dst_path):
    sys.exit("ERROR: Source and destination point to the same file.")

dst_dir = os.path.dirname(dst_path) or "."
os.makedirs(dst_dir, exist_ok=True)


def open_ro(path: str) -> sqlite3.Connection:
    uri = "file:" + urllib.parse.quote(path) + "?mode=ro"
    return sqlite3.connect(uri, uri=True)


src_con = open_ro(src_path)
try:
    integrity = src_con.execute("PRAGMA integrity_check").fetchone()[0]
    if integrity != "ok":
        sys.exit(f"ERROR: Source DB failed integrity_check: {integrity}")

    cols = {row[1] for row in src_con.execute("PRAGMA table_info('users')")}
    required = {"id", "name", "password", "created_at"}
    if not required.issubset(cols):
        sys.exit(f"ERROR: Source DB 'users' table missing required columns: found={sorted(cols)}, required={sorted(required)}")

    src_count = src_con.execute("SELECT COUNT(*) FROM users").fetchone()[0]

    if os.path.exists(dst_path):
        if not force:
            sys.exit(
                f"ERROR: Destination DB already exists at {dst_path}. "
                "Re-run with --force to back it up and replace it."
            )
        backup_dir = os.path.join(dst_dir, "backups")
        os.makedirs(backup_dir, exist_ok=True)
        stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
        bak_path = os.path.join(backup_dir, f"sqlite-pre-migrate-{stamp}.db")
        old_con = open_ro(dst_path)
        bak_con = sqlite3.connect(bak_path)
        try:
            old_con.backup(bak_con)
        finally:
            bak_con.close()
            old_con.close()
        os.chmod(bak_path, 0o600)
        print(f"Backed up existing destination DB to {bak_path}")

    fd, tmp_path = tempfile.mkstemp(prefix=".sqlite-migrate-", suffix=".db", dir=dst_dir)
    os.close(fd)
    try:
        tmp_con = sqlite3.connect(tmp_path)
        try:
            src_con.backup(tmp_con)
        finally:
            tmp_con.close()

        verify_con = open_ro(tmp_path)
        try:
            dst_integrity = verify_con.execute("PRAGMA integrity_check").fetchone()[0]
            if dst_integrity != "ok":
                sys.exit(f"ERROR: Migrated DB failed integrity_check: {dst_integrity}")
            dst_count = verify_con.execute("SELECT COUNT(*) FROM users").fetchone()[0]
            if dst_count != src_count:
                sys.exit(f"ERROR: Row count mismatch after migration (src={src_count}, dst={dst_count})")
        finally:
            verify_con.close()

        os.chmod(tmp_path, 0o600)
        os.replace(tmp_path, dst_path)
    except Exception:
        if os.path.exists(tmp_path):
            os.unlink(tmp_path)
        raise
finally:
    src_con.close()

print(f"Migrated SQLite DB successfully: {src_path} -> {dst_path}")
print(f"Verified PRAGMA integrity_check=ok, users={dst_count} rows (source left untouched)")
PY
