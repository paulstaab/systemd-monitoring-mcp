#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

HOST="${SMOKE_HOST:-127.0.0.1}"
PORT="${SMOKE_PORT:-8080}"
TOKEN="${SMOKE_TOKEN:-change-me-token-16}"
BINARY_PATH="${SMOKE_BINARY:-${ROOT_DIR}/target/release/systemd-monitoring-mcp}"
BASE_URL="http://${HOST}:${PORT}"
RATE_LIMIT_REQUESTS_PER_SECOND="${SMOKE_RATE_LIMIT_REQUESTS_PER_SECOND:-1000}"
RATE_LIMIT_BURST="${SMOKE_RATE_LIMIT_BURST:-1000}"

SERVER_LOG="$(mktemp -t systemd-monitoring-mcp-smoke.XXXXXX.log)"
SERVER_PID=""

cleanup() {
  if [[ -n "${smoke_policy:-}" ]]; then
    rm -f "$smoke_policy"
  fi
  if [[ -n "$SERVER_PID" ]] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
}
trap cleanup EXIT

fail() {
  echo "[smoke] FAIL: $1" >&2
  echo "[smoke] server log: $SERVER_LOG" >&2
  if [[ -f "$SERVER_LOG" ]]; then
    echo "[smoke] --- last server log lines ---" >&2
    tail -n 40 "$SERVER_LOG" >&2 || true
  fi
  exit 1
}

assert_contains() {
  local haystack="$1"
  local needle="$2"
  local message="$3"
  if [[ "$haystack" != *"$needle"* ]]; then
    fail "$message"
  fi
}

assert_not_contains() {
  local haystack="$1"
  local needle="$2"
  local message="$3"
  if [[ "$haystack" == *"$needle"* ]]; then
    fail "$message"
  fi
}

assert_systemd_status_response() {
  local scope="$1"
  local status_code="$2"
  local body="$3"
  local path="/systemd/${scope}/status"

  case "$status_code" in
    200)
      assert_contains "$body" "\"scope\":\"${scope}\"" "${path} body did not contain ${scope} scope"
      assert_contains "$body" '"status":"running"' "${path} body did not report running"
      ;;
    503)
      assert_contains "$body" '"code":"systemd_not_running"' "${path} 503 body did not contain systemd_not_running code"
      assert_contains "$body" "\"scope\":\"${scope}\"" "${path} 503 body did not contain ${scope} scope"
      assert_contains "$body" '"status":"' "${path} 503 body did not contain observed status"
      ;;
    *)
      fail "${path} returned status ${status_code}, expected 200 or 503"
      ;;
  esac
}

wait_for_health() {
  local attempts=0
  local max_attempts=60

  while (( attempts < max_attempts )); do
    if [[ -n "$SERVER_PID" ]] && ! kill -0 "$SERVER_PID" 2>/dev/null; then
      fail "server process exited before becoming healthy"
    fi

    if curl -sS "${BASE_URL}/health" >/dev/null 2>&1; then
      return 0
    fi
    attempts=$((attempts + 1))
    sleep 0.25
  done

  return 1
}

check_binary_available() {
  echo "[smoke] checking binary availability"

  if [[ ! -e "$BINARY_PATH" ]]; then
    fail "binary not found at ${BINARY_PATH}; build it first (for example: cargo build --release)"
  fi

  if [[ ! -x "$BINARY_PATH" ]]; then
    fail "binary exists but is not executable: ${BINARY_PATH}"
  fi
}

check_systemd_available() {
  echo "[smoke] checking systemd availability"

  local system_bus_socket="/run/dbus/system_bus_socket"
  if [[ ! -S "$system_bus_socket" ]]; then
    fail "system D-Bus socket is not available at ${system_bus_socket}"
  fi

  if command -v busctl >/dev/null 2>&1; then
    if busctl --system call \
      org.freedesktop.systemd1 \
      /org/freedesktop/systemd1 \
      org.freedesktop.DBus.Peer \
      Ping >/dev/null 2>&1; then
      return 0
    fi
    fail "systemd is not reachable on the system D-Bus (busctl ping failed)"
  fi

  if command -v dbus-send >/dev/null 2>&1; then
    if dbus-send --system \
      --dest=org.freedesktop.systemd1 \
      --type=method_call \
      --print-reply \
      /org/freedesktop/systemd1 \
      org.freedesktop.DBus.Peer.Ping >/dev/null 2>&1; then
      return 0
    fi
    fail "systemd is not reachable on the system D-Bus (dbus-send ping failed)"
  fi

  echo "[smoke] busctl/dbus-send not found; proceeding after socket-level availability check"
}

if [[ -n "${SMOKE_USER_ACCOUNT:-}" ]]; then
  [[ "$SMOKE_USER_ACCOUNT" =~ ^[a-zA-Z0-9._-]+\$?$ ]] || fail "invalid SMOKE_USER_ACCOUNT"
fi

policy_args=()
if [[ -n "${SMOKE_JOURNAL_UNIT:-}" ]]; then
  [[ -n "${SMOKE_USER_ACCOUNT:-}" ]] || fail "SMOKE_JOURNAL_UNIT requires SMOKE_USER_ACCOUNT"
  command -v jq >/dev/null || fail "restricted journal smoke test requires jq"
  command -v journalctl >/dev/null || fail "restricted journal smoke test requires journalctl"
  smoke_policy="$(mktemp)"
  jq -cn --arg account "$SMOKE_USER_ACCOUNT" --arg unit "$SMOKE_JOURNAL_UNIT" \
    '{version:1,system:{manager:["read"]},users:{($account):{manager:["read"],units:{($unit):["read","logs"]}}}}' >"$smoke_policy"
  policy_args=(--policy-file "$smoke_policy")
fi

check_binary_available
check_systemd_available

echo "[smoke] starting server binary ${BINARY_PATH} on ${HOST}:${PORT}"
MCP_API_TOKEN="$TOKEN" \
  MCP_USER_ACCOUNTS="${SMOKE_USER_ACCOUNT:-}" \
  BIND_ADDR="$HOST" \
  BIND_PORT="$PORT" \
  RATE_LIMIT_REQUESTS_PER_SECOND="$RATE_LIMIT_REQUESTS_PER_SECOND" \
  RATE_LIMIT_BURST="$RATE_LIMIT_BURST" \
  "$BINARY_PATH" "${policy_args[@]}" >"$SERVER_LOG" 2>&1 &
SERVER_PID="$!"

wait_for_health || fail "server did not become healthy in time"

echo "[smoke] checking GET /health"
health_body="$(curl -sS "${BASE_URL}/health")"
health_status="$(curl -sS -o /dev/null -w "%{http_code}" "${BASE_URL}/health")"
[[ "$health_status" == "200" ]] || fail "/health returned status ${health_status}, expected 200"
assert_contains "$health_body" '"status":"ok"' "/health body did not contain expected status"
[[ "$health_body" == '{"status":"ok"}' ]] || fail "/health exposed fields beyond the fixed public response"

echo "[smoke] checking unauthenticated /mcp"
unauthenticated_mcp_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":0,"method":"tools/list","params":{}}' \
  "${BASE_URL}/mcp")"
unauthenticated_mcp_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":0,"method":"tools/list","params":{}}' \
  "${BASE_URL}/mcp")"
[[ "$unauthenticated_mcp_status" == "401" ]] || fail "unauthenticated /mcp returned ${unauthenticated_mcp_status}, expected 401"
assert_contains "$unauthenticated_mcp_body" '"code":"missing_token"' "unauthenticated /mcp did not return missing_token"
assert_not_contains "$unauthenticated_mcp_body" '"result"' "unauthenticated /mcp exposed a JSON-RPC result"
assert_not_contains "$unauthenticated_mcp_body" '"tools"' "unauthenticated /mcp exposed tool metadata"


echo "[smoke] checking GET /systemd/system/status"
systemd_system_status_body="$(curl -sS -H "Authorization: Bearer ${TOKEN}" "${BASE_URL}/systemd/system/status")"
systemd_system_status_code="$(curl -sS -o /dev/null -w "%{http_code}" -H "Authorization: Bearer ${TOKEN}" "${BASE_URL}/systemd/system/status")"
assert_systemd_status_response "system" "$systemd_system_status_code" "$systemd_system_status_body"

if [[ -n "${SMOKE_USER_ACCOUNT:-}" ]]; then
  echo "[smoke] checking GET /systemd/${SMOKE_USER_ACCOUNT}/status"
  account_status_body="$(curl -sS -H "Authorization: Bearer ${TOKEN}" "${BASE_URL}/systemd/${SMOKE_USER_ACCOUNT}/status")"
  account_status_code="$(curl -sS -o /dev/null -w "%{http_code}" -H "Authorization: Bearer ${TOKEN}" "${BASE_URL}/systemd/${SMOKE_USER_ACCOUNT}/status")"
  assert_systemd_status_response "user" "$account_status_code" "$account_status_body" "$SMOKE_USER_ACCOUNT"
  assert_contains "$account_status_body" "\"account\":\"$SMOKE_USER_ACCOUNT\"" "status omitted the account"
fi

echo "[smoke] checking control without a manage grant"
manage_body="$(curl -fsS -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":180,"method":"tools/call","params":{"name":"manage_unit","arguments":{"scope":"system","unit":"smoke-denied.service","action":"start"}}}' \
  "${BASE_URL}/mcp")"
assert_contains "$manage_body" '"code":"unit_manage_denied"' "unit control did not require a manage grant"

if [[ -n "${SMOKE_JOURNAL_UNIT:-}" ]]; then
  account_uid="$(id -u "$SMOKE_USER_ACCOUNT")"
  journal_sample="$(journalctl --no-pager -n 1000 --since '6 days ago' -o json \
    "_SYSTEMD_OWNER_UID=$account_uid" "_SYSTEMD_USER_UNIT=$SMOKE_JOURNAL_UNIT" |
    jq -cs --arg uid "$account_uid" --arg unit "$SMOKE_JOURNAL_UNIT" '
      map(select(._SYSTEMD_OWNER_UID == $uid and ._SYSTEMD_USER_UNIT == $unit and
        (.CONTAINER_ID_FULL | type == "string" and length > 0))) | last')"
  [[ "$journal_sample" != "null" ]] || fail "no matching Podman journal record is readable by the monitoring identity"
  sample_cursor="$(jq -er '.__CURSOR' <<<"$journal_sample")"
  sample_seconds="$(jq -er '.__REALTIME_TIMESTAMP | tonumber / 1000000 | floor' <<<"$journal_sample")"
  start="$(date -u -d "@$sample_seconds" +%FT%TZ)"
  end="$(date -u -d "@$((sample_seconds + 1))" +%FT%TZ)"
  for scope in "$SMOKE_USER_ACCOUNT" system user both; do
    payload="$(jq -cn --arg scope "$scope" --arg unit "$SMOKE_JOURNAL_UNIT" --arg start "$start" --arg end "$end" \
      '{jsonrpc:"2.0",id:1,method:"tools/call",params:{name:"list_logs",arguments:{scope:$scope,unit:$unit,start_utc:$start,end_utc:$end,limit:1000}}}')"
    body="$(curl -fsS -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' -d "$payload" "${BASE_URL}/mcp")"
    if [[ "$scope" == "$SMOKE_USER_ACCOUNT" ]]; then
      jq -e --arg unit "$SMOKE_JOURNAL_UNIT" --arg cursor "$sample_cursor" \
        '.result.structuredContent.logs | all(.unit == $unit) and any(.cursor == $cursor)' \
        <<<"$body" >/dev/null || fail "restricted log query did not return the verified Podman entry"
    elif [[ "$scope" == both ]]; then
      jq -e --arg cursor "$sample_cursor" '.result.structuredContent.logs | any(.cursor == $cursor)' <<<"$body" >/dev/null
    else
      assert_contains "$body" '"code":"unit_access_denied"' "$scope bypassed restricted journal access"
    fi
  done
  recent_body="$(curl -fsS -H "Authorization: Bearer ${TOKEN}" -H 'Content-Type: application/json' \
    -d '{"jsonrpc":"2.0","id":181,"method":"resources/read","params":{"uri":"resource://logs/recent"}}' \
    "${BASE_URL}/mcp")"
  jq -e --arg unit "$SMOKE_JOURNAL_UNIT" \
    '.result.contents[0].text | fromjson | .logs | all(.unit == $unit)' <<<"$recent_body" >/dev/null \
    || fail "recent-log resource exposed a unit without log permission"
  echo "[smoke] restricted journal checks passed"
  exit 0
fi

echo "[smoke] checking GET /.well-known/mcp"
discovery_body="$(curl -sS "${BASE_URL}/.well-known/mcp")"
discovery_status="$(curl -sS -o /dev/null -w "%{http_code}" "${BASE_URL}/.well-known/mcp")"
[[ "$discovery_status" == "200" ]] || fail "/.well-known/mcp returned status ${discovery_status}, expected 200"
assert_contains "$discovery_body" '"mcp_endpoint":"/mcp"' "discovery did not advertise mcp endpoint"

echo "[smoke] checking POST /mcp initialize"
mcp_initialize_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","clientInfo":{"name":"smoke-client","version":"1.0.0"},"capabilities":{}}}' \
  "${BASE_URL}/mcp")"
mcp_initialize_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","clientInfo":{"name":"smoke-client","version":"1.0.0"},"capabilities":{}}}' \
  "${BASE_URL}/mcp")"
[[ "$mcp_initialize_status" == "200" ]] || fail "/mcp initialize returned status ${mcp_initialize_status}, expected 200"
assert_contains "$mcp_initialize_body" '"jsonrpc":"2.0"' "initialize did not return jsonrpc envelope"
assert_contains "$mcp_initialize_body" '"protocolVersion":"2024-11-05"' "initialize did not return protocolVersion"
assert_not_contains "$mcp_initialize_body" '"resultType"' "initialize returned a draft-only resultType field"


echo "[smoke] checking POST /mcp tools/list"
tools_list_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":12,"method":"tools/list","params":{}}' \
  "${BASE_URL}/mcp")"
tools_list_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":12,"method":"tools/list","params":{}}' \
  "${BASE_URL}/mcp")"
[[ "$tools_list_status" == "200" ]] || fail "/mcp tools/list returned status ${tools_list_status}, expected 200"
assert_contains "$tools_list_body" '"list_services"' "tools/list did not include list_services"
assert_contains "$tools_list_body" '"list_timers"' "tools/list did not include list_timers"
assert_contains "$tools_list_body" '"list_logs"' "tools/list did not include list_logs"
assert_contains "$tools_list_body" '"get_unit_status"' "tools/list did not include get_unit_status"
assert_contains "$tools_list_body" '"get_container_status"' "tools/list did not include get_container_status"
assert_contains "$tools_list_body" '"get_pod_status"' "tools/list did not include get_pod_status"
assert_not_contains "$tools_list_body" '"resultType"' "tools/list returned a draft-only resultType field"
assert_not_contains "$tools_list_body" '"cacheScope"' "tools/list returned a draft-only cacheScope field"
assert_not_contains "$tools_list_body" '"ttlMs"' "tools/list returned a draft-only ttlMs field"
assert_contains "$tools_list_body" 'state accepts active' "tools/list list_services guidance did not mention valid states"
assert_contains "$tools_list_body" 'sort accepts next, last, name, or state' "tools/list list_timers guidance did not mention valid sort values"
assert_contains "$tools_list_body" 'order accepts asc or desc' "tools/list list_timers guidance did not mention valid order values"
assert_contains "$tools_list_body" 'priority=\".*\"' "tools/list list_logs guidance did not mention invalid priority wildcard"
assert_contains "$tools_list_body" 'unit=\"\"' "tools/list list_logs guidance did not mention invalid empty unit"
assert_contains "$tools_list_body" 'Use grep' "tools/list list_logs guidance did not mention grep"

echo "[smoke] checking systemd manager scope selection"
for tool in list_services list_timers get_unit_status; do
  for scope in both " Both " "apps " smoke-unconfigured.invalid; do
    scope_body="$(curl -sS -X POST \
      -H "Authorization: Bearer ${TOKEN}" \
      -H "Content-Type: application/json" \
      -d "{\"jsonrpc\":\"2.0\",\"id\":171,\"method\":\"tools/call\",\"params\":{\"name\":\"${tool}\",\"arguments\":{\"scope\":\"${scope}\",\"unit\":\"smoke.service\"}}}" \
      "${BASE_URL}/mcp")"
    if [[ "$scope" != "smoke-unconfigured.invalid" ]]; then
      assert_contains "$scope_body" '"code":"invalid_scope"' "$tool accepted an invalid scope"
    else
      assert_contains "$scope_body" '"code":"user_scope_unavailable"' "$tool did not return the stable unavailable code"
      assert_contains "$scope_body" '"message":"Requested user scope is unavailable"' "$tool did not return the stable unavailable message"
    fi
  done
done

if [[ -n "${SMOKE_USER_ACCOUNT:-}" ]]; then
  echo "[smoke] checking the configured user manager"
  for tool in list_services list_timers; do
    selected_body="$(curl -sS -X POST \
      -H "Authorization: Bearer ${TOKEN}" \
      -H "Content-Type: application/json" \
      -d "{\"jsonrpc\":\"2.0\",\"id\":172,\"method\":\"tools/call\",\"params\":{\"name\":\"${tool}\",\"arguments\":{\"scope\":\"${SMOKE_USER_ACCOUNT}\",\"limit\":1}}}" \
      "${BASE_URL}/mcp")"
    assert_contains "$selected_body" '"structuredContent"' "$tool could not query the configured user manager"
    assert_contains "$selected_body" "\"account\":\"${SMOKE_USER_ACCOUNT}\"" "$tool did not identify the selected account"
    [[ "$selected_body" =~ \"returned\":[01][,\}] ]] \
      || fail "$tool did not respect the one-row limit"
    if [[ "$selected_body" =~ \"returned\":1[,\}] ]]; then
      assert_contains "$selected_body" '"unit_file_state":' "$tool omitted the nullable unit file state"
    fi
  done
fi

echo "[smoke] checking POST /mcp tools/call list_timers"
list_timers_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":125,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","limit":5,"include_persistent":true}}}' \
  "${BASE_URL}/mcp")"
list_timers_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":125,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","limit":5,"include_persistent":true}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_timers_status" == "200" ]] || fail "tools/call list_timers returned ${list_timers_status}, expected 200"
assert_contains "$list_timers_body" '"structuredContent"' "tools/call list_timers did not return structuredContent"
assert_contains "$list_timers_body" '"scope"' "tools/call list_timers did not include per-row scope"

echo "[smoke] checking POST /mcp tools/call list_timers overdue_only"
list_timers_overdue_only_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":126,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","overdue_only":true}}}' \
  "${BASE_URL}/mcp")"
list_timers_overdue_only_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":126,"method":"tools/call","params":{"name":"list_timers","arguments":{"scope":"system","overdue_only":true}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_timers_overdue_only_status" == "200" ]] || fail "tools/call list_timers overdue_only returned ${list_timers_overdue_only_status}, expected 200"
assert_contains "$list_timers_overdue_only_body" '"structuredContent"' "tools/call list_timers overdue_only did not return structuredContent"
assert_contains "$list_timers_overdue_only_body" '"timers"' "tools/call list_timers overdue_only did not return timers payload"

echo "[smoke] checking POST /mcp tools/call list_services with state filter"
list_services_filtered_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":121,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","state":"inactive"}}}' \
  "${BASE_URL}/mcp")"
list_services_filtered_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":121,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","state":"inactive"}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_services_filtered_status" == "200" ]] || fail "tools/call list_services filtered returned ${list_services_filtered_status}, expected 200"
assert_contains "$list_services_filtered_body" '"structuredContent"' "tools/call list_services filtered did not return structuredContent"

echo "[smoke] checking POST /mcp tools/call list_services with name_contains filter"
list_services_prefix_filtered_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":124,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","name_contains":"ssh"}}}' \
  "${BASE_URL}/mcp")"
list_services_prefix_filtered_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":124,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","name_contains":"ssh"}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_services_prefix_filtered_status" == "200" ]] || fail "tools/call list_services prefix filtered returned ${list_services_prefix_filtered_status}, expected 200"
assert_contains "$list_services_prefix_filtered_body" '"structuredContent"' "tools/call list_services prefix filtered did not return structuredContent"

echo "[smoke] checking POST /mcp tools/call list_services invalid state"
list_services_invalid_state_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":122,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","state":"running"}}}' \
  "${BASE_URL}/mcp")"
list_services_invalid_state_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":122,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","state":"running"}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_services_invalid_state_status" == "200" ]] || fail "tools/call list_services invalid state returned ${list_services_invalid_state_status}, expected 200"
assert_contains "$list_services_invalid_state_body" '"code":-32602' "tools/call list_services invalid state did not return invalid params error"
assert_contains "$list_services_invalid_state_body" '"invalid_state"' "tools/call list_services invalid state did not include invalid_state code"

echo "[smoke] checking POST /mcp resources/list"
resources_list_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":13,"method":"resources/list","params":{}}' \
  "${BASE_URL}/mcp")"
resources_list_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":13,"method":"resources/list","params":{}}' \
  "${BASE_URL}/mcp")"
[[ "$resources_list_status" == "200" ]] || fail "/mcp resources/list returned status ${resources_list_status}, expected 200"
assert_contains "$resources_list_body" '"resource://services/snapshot"' "resources/list missing service snapshot URI"
assert_contains "$resources_list_body" '"resource://services/failed"' "resources/list missing failed service snapshot URI"
assert_contains "$resources_list_body" '"resource://logs/recent"' "resources/list missing logs snapshot URI"

echo "[smoke] checking POST /mcp resources/read failed services snapshot"
failed_services_resource_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":123,"method":"resources/read","params":{"uri":"resource://services/failed"}}' \
  "${BASE_URL}/mcp")"
failed_services_resource_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":123,"method":"resources/read","params":{"uri":"resource://services/failed"}}' \
  "${BASE_URL}/mcp")"
[[ "$failed_services_resource_status" == "200" ]] || fail "resources/read failed services snapshot returned ${failed_services_resource_status}, expected 200"
assert_contains "$failed_services_resource_body" '"result"' "resources/read failed services snapshot did not return result"
assert_contains "$failed_services_resource_body" '"resource://services/failed"' "resources/read failed services snapshot did not include expected uri"

echo "[smoke] checking POST /mcp ping"
mcp_ping_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":2,"method":"ping"}' \
  "${BASE_URL}/mcp")"
mcp_ping_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":2,"method":"ping"}' \
  "${BASE_URL}/mcp")"
[[ "$mcp_ping_status" == "200" ]] || fail "/mcp ping returned status ${mcp_ping_status}, expected 200"
assert_contains "$mcp_ping_body" '"jsonrpc":"2.0"' "ping did not return jsonrpc envelope"
assert_contains "$mcp_ping_body" '"result":{}' "ping did not return empty result object"


echo "[smoke] checking POST /mcp ping with invalid token"
mcp_ping_invalid_token_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer invalid-token" \
  -d '{"jsonrpc":"2.0","id":3,"method":"ping"}' \
  "${BASE_URL}/mcp")"
mcp_ping_invalid_token_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer invalid-token" \
  -d '{"jsonrpc":"2.0","id":3,"method":"ping"}' \
  "${BASE_URL}/mcp")"
[[ "$mcp_ping_invalid_token_status" == "401" ]] || fail "/mcp ping with invalid token returned ${mcp_ping_invalid_token_status}, expected 401"
assert_contains "$mcp_ping_invalid_token_body" '"code":"invalid_token"' "/mcp ping with invalid token body did not contain invalid_token"

echo "[smoke] checking POST /mcp ping with same-length invalid token"
mcp_ping_same_length_invalid_token_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer change-me-token-17" \
  -d '{"jsonrpc":"2.0","id":33,"method":"ping"}' \
  "${BASE_URL}/mcp")"
mcp_ping_same_length_invalid_token_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer change-me-token-17" \
  -d '{"jsonrpc":"2.0","id":33,"method":"ping"}' \
  "${BASE_URL}/mcp")"
[[ "$mcp_ping_same_length_invalid_token_status" == "401" ]] || fail "/mcp ping with same-length invalid token returned ${mcp_ping_same_length_invalid_token_status}, expected 401"
assert_contains "$mcp_ping_same_length_invalid_token_body" '"code":"invalid_token"' "/mcp ping with same-length invalid token body did not contain invalid_token"

echo "[smoke] checking POST /mcp tools/call list_logs"
list_logs_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"list_logs","arguments":{"order":"desc","start_utc":"1970-01-01T00:00:00Z","end_utc":"1970-01-01T01:00:00Z","limit":10}}}' \
  "${BASE_URL}/mcp")"
list_logs_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"list_logs","arguments":{"order":"desc","start_utc":"1970-01-01T00:00:00Z","end_utc":"1970-01-01T01:00:00Z","limit":10}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_logs_status" == "200" ]] || fail "tools/call list_logs returned ${list_logs_status}, expected 200"
assert_contains "$list_logs_body" '"structuredContent"' "tools/call list_logs did not return structuredContent"
assert_contains "$list_logs_body" '"total_scanned"' "tools/call list_logs did not include total_scanned metadata"
assert_contains "$list_logs_body" '"window"' "tools/call list_logs did not include window metadata"

echo "[smoke] checking POST /mcp tools/call list_logs with scope=both"
list_logs_scope_both_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":129,"method":"tools/call","params":{"name":"list_logs","arguments":{"scope":"both","order":"desc","start_utc":"1970-01-01T00:00:00Z","end_utc":"1970-01-01T01:00:00Z","limit":10}}}' \
  "${BASE_URL}/mcp")"
list_logs_scope_both_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":129,"method":"tools/call","params":{"name":"list_logs","arguments":{"scope":"both","order":"desc","start_utc":"1970-01-01T00:00:00Z","end_utc":"1970-01-01T01:00:00Z","limit":10}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_logs_scope_both_status" == "200" ]] || fail "tools/call list_logs scope both returned ${list_logs_scope_both_status}, expected 200"
assert_contains "$list_logs_scope_both_body" '"structuredContent"' "tools/call list_logs scope both did not return structuredContent"

echo "[smoke] checking POST /mcp tools/call list_services invalid scope"
list_services_invalid_scope_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":130,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":""}}}' \
  "${BASE_URL}/mcp")"
list_services_invalid_scope_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":130,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":""}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_services_invalid_scope_status" == "200" ]] || fail "tools/call list_services invalid scope returned ${list_services_invalid_scope_status}, expected 200"
assert_contains "$list_services_invalid_scope_body" '"code":-32602' "tools/call list_services invalid scope did not return invalid params error"
assert_contains "$list_services_invalid_scope_body" '"invalid_scope"' "tools/call list_services invalid scope did not include invalid_scope code"

echo "[smoke] checking POST /mcp tools/call list_services"
list_services_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system"}}}' \
  "${BASE_URL}/mcp")"
list_services_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system"}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_services_status" == "200" ]] || fail "tools/call list_services returned ${list_services_status}, expected 200"
assert_contains "$list_services_body" '"structuredContent"' "tools/call list_services did not return structuredContent"
assert_contains "$list_services_body" '"services"' "tools/call list_services did not include services payload"
assert_contains "$list_services_body" '"scope"' "tools/call list_services did not include per-row scope"
assert_contains "$list_services_body" '"total"' "tools/call list_services did not include total metadata"
assert_contains "$list_services_body" '"returned"' "tools/call list_services did not include returned metadata"
assert_contains "$list_services_body" '"truncated"' "tools/call list_services did not include truncated metadata"
assert_contains "$list_services_body" '"generated_at_utc"' "tools/call list_services did not include generated_at_utc metadata"

echo "[smoke] checking POST /mcp tools/call list_services summary"
list_services_summary_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":161,"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system","summary":true,"limit":1}}}' \
  "${BASE_URL}/mcp")"
assert_contains "$list_services_summary_body" '"summary"' "tools/call list_services summary did not include summary block"
assert_contains "$list_services_summary_body" '"counts_by_active_state"' "tools/call list_services summary missing counts_by_active_state"
assert_contains "$list_services_summary_body" '"failed_units"' "tools/call list_services summary missing failed_units"
assert_contains "$list_services_summary_body" '"total"' "tools/call list_services summary missing total metadata"
assert_contains "$list_services_summary_body" '"returned"' "tools/call list_services summary missing returned metadata"
assert_contains "$list_services_summary_body" '"truncated"' "tools/call list_services summary missing truncated metadata"
assert_contains "$list_services_summary_body" '"returned":1' "tools/call list_services summary did not apply limit"

echo "[smoke] checking malformed JSON-RPC request id"
invalid_id_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":{},"method":"tools/call","params":{"name":"list_services","arguments":{"scope":"system"}}}' \
  "${BASE_URL}/mcp")"
assert_contains "$invalid_id_body" '"code":-32600' "malformed JSON-RPC id did not return invalid request"
assert_contains "$invalid_id_body" '"id":null' "malformed JSON-RPC id response did not use null id"

echo "[smoke] checking POST /mcp tools/call list_logs invalid limit"
list_logs_invalid_limit_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"1970-01-01T00:00:00Z","end_utc":"1970-01-01T01:00:00Z","limit":1001}}}' \
  "${BASE_URL}/mcp")"
list_logs_invalid_limit_status="$(curl -sS -o /dev/null -w "%{http_code}" -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"1970-01-01T00:00:00Z","end_utc":"1970-01-01T01:00:00Z","limit":1001}}}' \
  "${BASE_URL}/mcp")"
[[ "$list_logs_invalid_limit_status" == "200" ]] || fail "tools/call list_logs invalid limit returned ${list_logs_invalid_limit_status}, expected 200"
assert_contains "$list_logs_invalid_limit_body" '"code":-32602' "tools/call list_logs invalid limit did not return invalid params error"
assert_contains "$list_logs_invalid_limit_body" '"invalid_limit"' "tools/call list_logs invalid limit did not include invalid_limit code"

echo "[smoke] checking POST /mcp tools/call list_logs summary"
list_logs_summary_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":162,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"1970-01-01T00:00:00Z","end_utc":"1970-01-01T01:00:00Z","summary":true}}}' \
  "${BASE_URL}/mcp")"
assert_contains "$list_logs_summary_body" '"summary"' "tools/call list_logs summary did not include summary block"
assert_contains "$list_logs_summary_body" '"counts_by_unit"' "tools/call list_logs summary missing counts_by_unit"
assert_contains "$list_logs_summary_body" '"top_messages"' "tools/call list_logs summary missing top_messages"
assert_contains "$list_logs_summary_body" '"total_scanned"' "tools/call list_logs summary missing total_scanned metadata"
assert_contains "$list_logs_summary_body" '"returned"' "tools/call list_logs summary missing returned metadata"
assert_contains "$list_logs_summary_body" '"truncated"' "tools/call list_logs summary missing truncated metadata"

echo "[smoke] checking detailed unit status when a service row is available"
unit_fixture="$(printf '%s' "$list_services_body" | sed -n 's/.*"unit":"\([^"]*\.service\)".*/\1/p' | head -n 1)"
if [[ -n "$unit_fixture" ]]; then
  unit_status_body="$(curl -sS -X POST \
    -H "Content-Type: application/json" \
    -H "Authorization: Bearer ${TOKEN}" \
    -d "{\"jsonrpc\":\"2.0\",\"id\":170,\"method\":\"tools/call\",\"params\":{\"name\":\"get_unit_status\",\"arguments\":{\"scope\":\"system\",\"unit\":\"${unit_fixture}\"}}}" \
    "${BASE_URL}/mcp")"
  assert_contains "$unit_status_body" '"structuredContent"' "get_unit_status did not return structuredContent"
  assert_contains "$unit_status_body" '"failed_dependencies"' "get_unit_status did not include failed_dependencies"
  assert_contains "$unit_status_body" '"recent_transitions"' "get_unit_status did not include recent_transitions"
fi

if command -v podman >/dev/null 2>&1; then
  container_fixture="$(podman ps -aq --no-trunc 2>/dev/null | head -n 1 || true)"
  if [[ -n "$container_fixture" ]]; then
    container_body="$(curl -sS -X POST \
      -H "Content-Type: application/json" \
      -H "Authorization: Bearer ${TOKEN}" \
      -d "{\"jsonrpc\":\"2.0\",\"id\":171,\"method\":\"tools/call\",\"params\":{\"name\":\"get_container_status\",\"arguments\":{\"container\":\"${container_fixture}\"}}}" \
      "${BASE_URL}/mcp")"
    assert_contains "$container_body" '"structuredContent"' "get_container_status did not return structuredContent"
    assert_not_contains "$container_body" '"create_command"' "get_container_status exposed create_command"
    assert_not_contains "$container_body" '"source"' "get_container_status exposed a host mount source"
  fi
fi

echo "[smoke] checking a cursor-capable journal page"
logs_page_body="$(curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${TOKEN}" \
  -d '{"jsonrpc":"2.0","id":172,"method":"tools/call","params":{"name":"list_logs","arguments":{"start_utc":"1970-01-01T00:00:00Z","end_utc":"2100-01-01T00:00:00Z","allow_large_window":true,"limit":1}}}' \
  "${BASE_URL}/mcp")"
assert_contains "$logs_page_body" '"next_cursor"' "list_logs page did not include next_cursor"

if command -v jq >/dev/null 2>&1; then
  next_cursor="$(printf '%s' "$logs_page_body" | jq -r '.result.structuredContent.next_cursor // empty')"
  if [[ -n "$next_cursor" ]]; then
    second_page_payload="$(jq -cn --arg cursor "$next_cursor" '{jsonrpc:"2.0",id:173,method:"tools/call",params:{name:"list_logs",arguments:{start_utc:"1970-01-01T00:00:00Z",end_utc:"2100-01-01T00:00:00Z",allow_large_window:true,limit:1,cursor:$cursor}}}')"
    second_page_body="$(curl -sS -X POST \
      -H "Content-Type: application/json" \
      -H "Authorization: Bearer ${TOKEN}" \
      -d "$second_page_payload" \
      "${BASE_URL}/mcp")"
    assert_contains "$second_page_body" '"structuredContent"' "list_logs second cursor page did not return structuredContent"
  else
    echo "[smoke] first journal page was exhausted; skipping second cursor page"
  fi
else
  echo "[smoke] jq not available; skipping second cursor page"
fi

echo "[smoke] PASS"
