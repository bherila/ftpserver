#!/usr/bin/env bash
# Runs a command with a throwaway Garage server, described by the TEST_S3_* variables.
#   scripts/with-garage.sh python3 tests/e2e.py --storage s3
set -euo pipefail

dir=$(mktemp -d)
garage_pid=
# shellcheck disable=SC2317,SC2329 # called by the trap
cleanup() {
  [[ -z $garage_pid ]] || { kill "$garage_pid" && wait "$garage_pid"; } 2>/dev/null || true
  rm -rf "$dir"
}
trap cleanup EXIT

read -r s3_port rpc_port < <(python3 -c '
import socket
socks = [socket.create_server(("127.0.0.1", 0)) for _ in range(2)]
print(*(s.getsockname()[1] for s in socks))')

cat >"$dir/garage.toml" <<TOML
metadata_dir = "$dir/meta"
data_dir = "$dir/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:$rpc_port"
rpc_public_addr = "127.0.0.1:$rpc_port"
rpc_secret = "$(openssl rand -hex 32)"
[s3_api]
s3_region = "garage"
api_bind_addr = "127.0.0.1:$s3_port"
TOML

export TEST_S3_ENDPOINT="http://127.0.0.1:$s3_port" TEST_S3_REGION=garage TEST_S3_BUCKET=ftp
TEST_S3_ACCESS_KEY_ID="GK$(openssl rand -hex 12)"
TEST_S3_SECRET_ACCESS_KEY="$(openssl rand -hex 32)"
export TEST_S3_ACCESS_KEY_ID TEST_S3_SECRET_ACCESS_KEY

GARAGE_DEFAULT_ACCESS_KEY=$TEST_S3_ACCESS_KEY_ID \
  GARAGE_DEFAULT_SECRET_KEY=$TEST_S3_SECRET_ACCESS_KEY \
  GARAGE_DEFAULT_BUCKET=$TEST_S3_BUCKET \
  garage -c "$dir/garage.toml" server --single-node --default-bucket >"$dir/log" 2>&1 &
garage_pid=$!

for _ in $(seq 100); do
  if garage -c "$dir/garage.toml" bucket info "$TEST_S3_BUCKET" >/dev/null 2>&1; then
    "$@"
    exit
  fi
  sleep 0.1
done
cat "$dir/log" >&2
echo "Garage did not start" >&2
exit 1
