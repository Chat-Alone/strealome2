#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

echo "Step 1/2: Backing up SQLite database before update..."
"${SCRIPT_DIR}/backup-db.sh"

echo "Step 2/2: Pulling latest images and restarting stack..."
exec "${SCRIPT_DIR}/up.sh" "$@"
