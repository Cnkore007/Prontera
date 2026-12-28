#!/usr/bin/env bash
# End-to-end verification for /prontera/metrics operator auth, schema, and message counters.
# Reuses only the invented fixture setup from e2e.sh; no exported/client data is used.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v jq >/dev/null 2>&1; then
  echo "error: jq is required for metrics E2E assertions" >&2
  exit 1
fi

# Load the existing throwaway-server/fixture preamble, stopping before starting prontera-server.
# Use eval instead of `source <(...)` so the script also works on macOS's Bash 3.2.
eval "$(sed '/^RUST_LOG=.*target\/debug\/prontera-server/,$d' scripts/e2e.sh)"

operator_token="e2e-metrics-op-$$"
awk -v tok="$operator_token" '
  /^\[accounts\]$/ { print; print "operator_token = \"" tok "\""; next }
  /^reconnect_grace_seconds = 0$/ { print "reconnect_grace_seconds = 20"; next }
  { print }
' "$tmp/prontera.toml" > "$tmp/prontera.toml.new"
mv "$tmp/prontera.toml.new" "$tmp/prontera.toml"

RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!

for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    echo "server exited during startup" >&2
    exit 1
  fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null

# 1. Operator authentication: missing or wrong token must return 404.
status_missing="$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$http_port/prontera/metrics")"
[[ "$status_missing" == "404" ]] || { echo "expected 404 without operator header, got $status_missing" >&2; exit 1; }

status_wrong="$(curl -s -o /dev/null -w '%{http_code}' -H "x-prontera-operator: wrong-token" "http://127.0.0.1:$http_port/prontera/metrics")"
[[ "$status_wrong" == "404" ]] || { echo "expected 404 with wrong operator token, got $status_wrong" >&2; exit 1; }

# 2. Authorized loopback request returns 200 with preserved tcp/world/database + additive inbound/outbound.
baseline_http="$(curl -s -w '\n%{http_code}' -H "x-prontera-operator: $operator_token" "http://127.0.0.1:$http_port/prontera/metrics")"
baseline_code="${baseline_http##*$'\n'}"
baseline_json="${baseline_http%$'\n'*}"
[[ "$baseline_code" == "200" ]] || { echo "expected 200 with valid operator token, got $baseline_code" >&2; exit 1; }

jq -e '
  (.tcp | type == "object") and
  (.world | type == "object") and
  (.http | type == "object") and
  (.anticheat | type == "object") and
  (.database | type == "object") and
  (.inbound | type == "object") and
  (.outbound | type == "object")
' <<<"$baseline_json" >/dev/null

# 3. Run existing ro3-bot exercising role create, select, walk refusal, and reconnect.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "metrics-$$" \
  --credential "metrics-password" \
  --create-role MetricsBot \
  --expect-walk-refused \
  --reconnect-after-seconds 1 \
  --reconnect-hold-seconds 1 \
  --timeout-seconds 15 2>&1 | tee "$tmp/bot.log"

# 4. Poll until TCP connections settle back to baseline and inbound handlers finish.
baseline_active="$(jq -r '.tcp.connections_active' <<<"$baseline_json")"
after_json=""
for _ in $(seq 1 100); do
  after_json="$(curl -sf -H "x-prontera-operator: $operator_token" "http://127.0.0.1:$http_port/prontera/metrics")"
  if jq -e --argjson active "$baseline_active" '
    (.tcp.connections_active == $active) and
    ([.inbound[] | (.completed + .failed == .count)] | all)
  ' <<<"$after_json" >/dev/null; then
    break
  fi
  sleep 0.1
done

jq -e --argjson base "$baseline_json" '
  (.tcp.connections_active == $base.tcp.connections_active) and
  (.tcp.connections_total >= ($base.tcp.connections_total + 2)) and
  (.tcp.frames_in > $base.tcp.frames_in) and
  (.tcp.frames_out > $base.tcp.frames_out) and
  (.tcp.bytes_in > $base.tcp.bytes_in) and
  (.tcp.bytes_out > $base.tcp.bytes_out) and
  (.world.messages > $base.world.messages) and
  (.world.role_creates >= 1) and
  (.world.role_selects >= 1) and
  (.world.walk_refused >= 1) and
  (.world | has("walk_dropped_dead_or_frozen") and has("walk_dropped_carry_predated") and has("gate_unencrypted_connect_refused") and has("gate_invalid_sign_refused") and has("gate_switch_account_mismatch") and has("gate_reconnect_rate_limited") and has("gate_reconnect_refused") and has("gate_ip_conn_limited") and has("skill_cast_cooldown_refused") and has("ride_invalid_face_refused") and has("vehicle_out_of_range_refused")) and
  (.http | has("login_rate_limited") and has("login_refused") and has("gift_rate_limited_ip") and has("gift_rate_limited_account") and has("gift_auth_refused") and has("gift_role_mismatch") and has("gift_invalid_code") and has("operator_denied")) and
  (.http.operator_denied >= 2) and
  (.anticheat.walk_refused_total == (.world.walk_refused + .world.walk_refused_log_only)) and
  (.anticheat.walk_refused_log_only == .world.walk_refused_log_only) and
  (.anticheat.abnormal_movement_total == (.anticheat.walk_refused_total + .world.walk_dropped_dead_or_frozen + .world.walk_dropped_carry_predated + .world.ride_invalid_face_refused)) and
  (.anticheat.action_abuse_total == (.world.skill_cast_cooldown_refused + .world.vehicle_out_of_range_refused)) and
  (.anticheat.gate_abuse_total == (.world.gate_unencrypted_connect_refused + .world.gate_invalid_sign_refused + .world.gate_switch_account_mismatch + .world.gate_reconnect_refused + .world.gate_ip_conn_limited)) and
  (.anticheat.http_abuse_total == (.http.login_rate_limited + .http.login_refused + .http.gift_rate_limited_ip + .http.gift_rate_limited_account + .http.gift_auth_refused + .http.gift_role_mismatch + .http.gift_invalid_code + .http.operator_denied)) and
  (.database.jobs_total > $base.database.jobs_total) and
  (.database | has("groups_total") and has("group_jobs_max") and has("failures_total") and has("last_group_us")) and

  # Inbound WALK (msg_id::WALK = 31082) counter & upstream FixedHistogram shape.
  (.inbound["31082"].count >= 1) and
  (.inbound["31082"].handlingMs.count == .inbound["31082"].count) and
  ((.inbound["31082"].handlingMs | keys | sort) == ["bounds","buckets","count","max","min","p50","p99","sum"]) and
  ((.inbound["31082"].handlingMs.bounds | length) == 36) and
  ((.inbound["31082"].handlingMs.buckets | length) == 36) and

  # Inbound balance invariants across all labels.
  ([.inbound[] | (.completed + .failed == .count and .handlingMs.count == .count)] | all) and
  (.world.messages == ([.inbound[] | .count] | add // 0)) and

  # Outbound Phonest frame counters: wrapped game messages use frame index 2 (EntityMessage),
  # plus EntityInfo frame 4; tcp.frames_out equals sum of all outbound label counts.
  (.outbound["2"].count >= 1) and
  (.outbound["2"].bytes > 0) and
  (.outbound["4"].count >= 1) and
  (.tcp.frames_out == ([.outbound[] | .count] | add // 0)) and
  (([.outbound[] | .bytes] | add // 0) > 0)
' <<<"$after_json" >/dev/null || {
  echo "metrics assertion failed; snapshot was:" >&2
  echo "$after_json" | jq . >&2
  exit 1
}

# 5. Repeated unauthorized requests must not disturb world/inbound/outbound snapshots.
for _ in 1 2 3; do
  code1="$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$http_port/prontera/metrics")"
  code2="$(curl -s -o /dev/null -w '%{http_code}' -H "x-prontera-operator: bad-$_" "http://127.0.0.1:$http_port/prontera/metrics")"
  [[ "$code1" == "404" && "$code2" == "404" ]] || { echo "unauthorized probe returned $code1/$code2" >&2; exit 1; }
done

final_json="$(curl -sf -H "x-prontera-operator: $operator_token" "http://127.0.0.1:$http_port/prontera/metrics")"
jq -e --argjson prev "$after_json" '
  def stable_world:
    del(
      .ticks_total,
      .tick_duration_ms,
      .max_tick_ms,
      .slow_ticks_total,
      .slow_tick_streak,
      .slow_tick_max_streak,
      .slow_tick_alerts_total
    );
  (.world | stable_world) == ($prev.world | stable_world) and
  (.world.ticks_total >= $prev.world.ticks_total) and
  (.inbound == $prev.inbound) and
  (.outbound == $prev.outbound) and
  (.http.operator_denied == ($prev.http.operator_denied + 6)) and
  (.anticheat.http_abuse_total == ($prev.anticheat.http_abuse_total + 6)) and
  (.anticheat.abnormal_movement_total == $prev.anticheat.abnormal_movement_total) and
  (.anticheat.action_abuse_total == $prev.anticheat.action_abuse_total) and
  (.anticheat.gate_abuse_total == $prev.anticheat.gate_abuse_total)
' <<<"$final_json" >/dev/null || {
  echo "unauthorized probes changed metrics snapshot" >&2
  exit 1
}

echo "metrics e2e passed on ports $http_port/$micro_port/$game_port"
