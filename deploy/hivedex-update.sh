#!/usr/bin/env bash
# Deploys the latest published hivedex GitHub release to this server's docker compose stack.
# Run by deploy/hivedex-update.timer. Settings (optional) in ~/hivedex-deploy/env:
#   HIVEDEX_COMPOSE_PROFILES=mm,buyback   compose profiles this server runs (required if it runs the bots)
#   HIVEDEX_DIR=~/hivedex                 live compose directory (.env, Caddyfile, mm-config stay untouched)
# A release that fails to build or become healthy is rolled back and not retried until
# ~/hivedex-deploy/failed-<tag> is deleted. Status: ~/hivedex-deploy/status, logs: journalctl --user -u hivedex-update.
set -euo pipefail

REPO=${HIVEDEX_REPO:-CryptoGnome/hivedex}
LIVE=${HIVEDEX_DIR:-$HOME/hivedex}
WORK=${HIVEDEX_DEPLOY_DIR:-$HOME/hivedex-deploy}
PROFILES=${HIVEDEX_COMPOSE_PROFILES:-}
PROJECT=${HIVEDEX_COMPOSE_PROJECT:-hivedex}
HEALTH_TIMEOUT=${HIVEDEX_HEALTH_TIMEOUT_SECS:-1800}

mkdir -p "$WORK" && chmod 700 "$WORK"
exec 9>"$WORK/lock"
flock -n 9 || { echo "another update is running"; exit 0; }

log() { echo "$(date -u +%FT%TZ) $*"; }
status() { log "$*"; echo "$(date -u +%FT%TZ) $*" > "$WORK/status"; }
compose() { (cd "$LIVE" && COMPOSE_PROFILES="$PROFILES" docker compose -p "$PROJECT" "$@"); }
sync_into_live() {
  rsync -a --delete --exclude=/target --exclude=/.env --exclude=/Caddyfile \
    --exclude=/mm-config --exclude=/.deployed-version "$1"/ "$LIVE"/
}
all_healthy() {
  local deadline=$((SECONDS + HEALTH_TIMEOUT)) bad restarting_since=0
  while ((SECONDS < deadline)); do
    bad=$(docker ps -a --filter "label=com.docker.compose.project=$PROJECT" \
      --format '{{.Names}} {{.State}} {{.Status}}' | grep -v ' running .*(healthy)' | grep -v 'caddy' || true)
    [[ -z $bad ]] && return 0
    if grep -q ' restarting ' <<<"$bad"; then
      ((restarting_since)) || restarting_since=$SECONDS
      if ((SECONDS - restarting_since >= 120)); then
        log "crash loop: $bad"
        return 1
      fi
    else
      restarting_since=0
    fi
    sleep 15
  done
  log "not healthy after ${HEALTH_TIMEOUT}s: $bad"
  return 1
}

tag=$(curl -fsS --max-time 20 -H 'Accept: application/vnd.github+json' \
  "https://api.github.com/repos/$REPO/releases/latest" | jq -r .tag_name)
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || { log "unexpected latest release tag '$tag'"; exit 1; }
current=$(cat "$LIVE/.deployed-version" 2>/dev/null || echo none)
[[ $tag == "$current" ]] && exit 0
if [[ -e $WORK/failed-$tag ]]; then exit 0; fi

status "deploying $tag (was $current)"
src="$WORK/src-$tag"
rm -rf "$src" && mkdir -p "$src"
curl -fsSL --max-time 300 "https://github.com/$REPO/archive/refs/tags/$tag.tar.gz" | tar -xz -C "$src" --strip-components=1
if ! grep -q "^version = \"${tag#v}\"" "$src/Cargo.toml"; then
  touch "$WORK/failed-$tag"; status "FAILED $tag: Cargo.toml version does not match"; exit 1
fi

rsync -a --delete --exclude=/target "$LIVE"/ "$WORK/previous"/
sync_into_live "$src"
if compose build && compose up -d --remove-orphans && all_healthy; then
  echo "$tag" > "$LIVE/.deployed-version"
  rm -rf "$src"
  status "deployed $tag"
  exit 0
fi

touch "$WORK/failed-$tag"
status "FAILED $tag: rolling back to $current"
rsync -a --delete --exclude=/target "$WORK/previous"/ "$LIVE"/
if compose build && compose up -d --remove-orphans && all_healthy; then
  status "FAILED $tag: rolled back to $current"
else
  status "FAILED $tag: ROLLBACK TO $current ALSO FAILED, check the server"
fi
exit 1
