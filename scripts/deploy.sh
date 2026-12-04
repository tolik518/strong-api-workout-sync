#!/usr/bin/env bash
# Deploys a git ref (branch, tag or commit) of this repository to the server.
# Used by .github/workflows/deploy.yml and for manual deploys.
#
# Usage:
#   SSH_TARGET=user@host SSH_PATH=/path/to/checkout scripts/deploy.sh <ref> [options]
#
# Options:
#   --token-file <file>  upload a Strong token file (from `strong-sync-service login`) to
#                        $SSH_PATH/strong-tokens.json. Delete your local copy afterwards:
#                        refresh tokens are single-use, two copies invalidate each other.
#   --run                run the sync once after deploying and show its output
#
# Environment: SSH_TARGET, SSH_PATH (required), SSH_KEY (optional identity file).
#
# On the server, $SSH_PATH is a clean git checkout of this repository containing .env.
# The ClickHouse container is never touched (compose --no-deps).
set -euo pipefail

usage() { sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

REF=""
TOKEN_FILE=""
RUN_ONCE=false
while [ $# -gt 0 ]; do
    case "$1" in
        --token-file) TOKEN_FILE=${2:?--token-file needs a file}; shift 2 ;;
        --run) RUN_ONCE=true; shift ;;
        -h|--help) usage ;;
        -*) echo "Unknown option $1" >&2; usage 1 ;;
        *) [ -z "$REF" ] || usage 1; REF=$1; shift ;;
    esac
done
[ -n "$REF" ] || usage 1
: "${SSH_TARGET:?SSH_TARGET (user@host) must be set}"
: "${SSH_PATH:?SSH_PATH (checkout directory on the server) must be set}"

SSH=(ssh -o BatchMode=yes)
[ -n "${SSH_KEY:-}" ] && SSH+=(-i "$SSH_KEY")
SSH+=("$SSH_TARGET")

if [ -n "$TOKEN_FILE" ]; then
    [ -f "$TOKEN_FILE" ] || { echo "Token file $TOKEN_FILE not found" >&2; exit 1; }
    echo "==> Uploading token file"
    local_sum=$(sha256sum "$TOKEN_FILE" | cut -d' ' -f1)
    "${SSH[@]}" "umask 077 && cat > '$SSH_PATH/strong-tokens.json.upload'" < "$TOKEN_FILE"
    remote_sum=$("${SSH[@]}" "sha256sum '$SSH_PATH/strong-tokens.json.upload'" | cut -d' ' -f1)
    if [ "$local_sum" != "$remote_sum" ]; then
        echo "Token file checksum mismatch, aborting" >&2
        exit 1
    fi
    "${SSH[@]}" "mv '$SSH_PATH/strong-tokens.json.upload' '$SSH_PATH/strong-tokens.json'"
fi

echo "==> Deploying $REF to $SSH_TARGET:$SSH_PATH"
"${SSH[@]}" bash -s -- "$SSH_PATH" "$REF" "$RUN_ONCE" <<'REMOTE'
set -euo pipefail
SSH_PATH=$1 REF=$2 RUN_ONCE=$3
SERVICE=strong-sync-service
cd "$SSH_PATH"

if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    echo "Checkout has local changes, refusing to deploy:" >&2
    git status --short --untracked-files=no >&2
    exit 1
fi

git fetch --tags origin "$REF"
SHA=$(git rev-parse FETCH_HEAD)
git checkout --detach "$SHA"
VERSION=$(grep '^version' strong-sync-service/Cargo.toml | head -n 1 | cut -d'"' -f2)
export VERSION
echo "==> $SHA (strong-sync-service $VERSION)"

echo "==> Building image $SERVICE:$VERSION"
docker compose build "$SERVICE"

echo "==> Replacing the container"
# strong-api-fetch: container name before the rename
for old in strong-api-fetch "$SERVICE"; do
    if docker container inspect "$old" >/dev/null 2>&1; then
        docker rm -f "$old" >/dev/null
        echo "removed $old"
    fi
done
docker compose up -d --no-deps "$SERVICE"

sleep 3
if [ "$(docker inspect -f '{{.State.Running}}' "$SERVICE" 2>/dev/null)" != "true" ]; then
    echo "ERROR: container $SERVICE is not running:" >&2
    docker logs "$SERVICE" >&2 || true
    exit 1
fi
docker exec "$SERVICE" strong-sync-service --version

if [ "$RUN_ONCE" = true ]; then
    echo "==> Running the sync once"
    docker exec "$SERVICE" strong-sync-service 2>&1 | grep -v '^Inserting row' | tail -n 20
fi
echo "Deployment successful"
REMOTE
