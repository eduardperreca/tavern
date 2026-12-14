#!/usr/bin/env bash
# Throwaway Synapse on 127.0.0.1:8008 with test users and fixtures.
# Users: alice, bob (password test-pass-123). Recreated from scratch on every run.
set -euo pipefail

NAME=tavern-synapse
IMAGE=matrixdotorg/synapse:latest
HS=http://127.0.0.1:8008/_matrix/client/v3

docker rm -f "$NAME" >/dev/null 2>&1 || true
docker volume rm "$NAME" >/dev/null 2>&1 || true

docker run --rm -v "$NAME":/data -e SYNAPSE_SERVER_NAME=localhost -e SYNAPSE_REPORT_STATS=no "$IMAGE" generate >/dev/null
# Rate limits get in the way of fixtures and tests. The generated file lacks a trailing newline.
docker run --rm -i -v "$NAME":/data --entrypoint sh "$IMAGE" -c 'printf "\n" >> /data/homeserver.yaml && cat >> /data/homeserver.yaml' <<'EOF'
rc_message: {per_second: 1000, burst_count: 1000}
rc_login:
  address: {per_second: 1000, burst_count: 1000}
  account: {per_second: 1000, burst_count: 1000}
  failed_attempts: {per_second: 1000, burst_count: 1000}
rc_joins:
  local: {per_second: 1000, burst_count: 1000}
  remote: {per_second: 1000, burst_count: 1000}
rc_room_creation: {per_second: 1000, burst_count: 1000}
EOF

docker run -d --name "$NAME" -p 127.0.0.1:8008:8008 -v "$NAME":/data "$IMAGE" >/dev/null
until curl -sf http://127.0.0.1:8008/health >/dev/null; do sleep 1; done

for u in alice bob; do
  docker exec "$NAME" register_new_matrix_user -u "$u" -p test-pass-123 --no-admin -c /data/homeserver.yaml http://localhost:8008 >/dev/null
done

json() { python3 -c "import sys, json; print(json.load(sys.stdin)['$1'])"; }
token() {
  curl -sf -X POST "$HS/login" \
    -d "{\"type\":\"m.login.password\",\"identifier\":{\"type\":\"m.id.user\",\"user\":\"$1\"},\"password\":\"test-pass-123\"}" | json access_token
}
BOB=$(token bob)
ALICE=$(token alice)
create() { curl -sf -X POST -H "Authorization: Bearer $BOB" "$HS/createRoom" -d "$1" | json room_id; }
say() {
  curl -sf -X PUT -H "Authorization: Bearer $BOB" "$HS/rooms/$1/send/m.room.message/$RANDOM$RANDOM" \
    -d "{\"msgtype\":\"m.text\",\"body\":\"$2\"}" >/dev/null
}

SPACE=$(create '{"name":"Rust Italia","preset":"public_chat","creation_content":{"type":"m.space"}}')
GENERAL=$(create '{"name":"general","preset":"public_chat"}')
RANDOM_ROOM=$(create '{"name":"random","preset":"public_chat"}')
curl -sf -X PUT -H "Authorization: Bearer $BOB" "$HS/rooms/$SPACE/state/m.space.child/$GENERAL" -d '{"via":["localhost"]}' >/dev/null
for room in "$SPACE" "$GENERAL" "$RANDOM_ROOM"; do
  curl -sf -X POST -H "Authorization: Bearer $ALICE" "$HS/join/$room" -d '{}' >/dev/null
done
for i in $(seq 1 60); do say "$GENERAL" "general message $i"; done
say "$RANDOM_ROOM" "hello from random"

echo "Synapse on http://127.0.0.1:8008 — log in as alice / test-pass-123"
