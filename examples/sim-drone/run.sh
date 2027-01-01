#!/usr/bin/env bash
# Copyright 2026 Anton Gravestam
# SPDX-License-Identifier: Apache-2.0
# Run the simulated drone (examples/sim-drone) as a robot, in the background.
#
#   examples/sim-drone/run.sh start     # build, start, and keep it running
#   examples/sim-drone/run.sh status    # is it running, and does the cloud see it?
#   examples/sim-drone/run.sh stop
#   examples/sim-drone/run.sh log
#   examples/sim-drone/run.sh autostart        # from now on, start it at every login (macOS)
#   examples/sim-drone/run.sh autostart off
#   ENROL_TOKEN=seyd_enr_… examples/sim-drone/run.sh enrol    # once, before the first start
#
# Overrides: SIGNAL_URL, ROBOT_ID. For a local cloud without accounts add
# SEYD_ALLOW_ANONYMOUS_PILOTS=1. It stops only what it started: other robots on
# this machine are left alone. A Mac that sleeps takes the drone offline with it;
# it comes back within half a minute of the Mac waking. With `autostart` it also
# starts when you log in, and `stop` lasts until the next login or `start`.
set -euo pipefail
cd "$(dirname "$0")/../.."
export PATH="$HOME/.cargo/bin:$PATH"
export SIGNAL_URL="${SIGNAL_URL:-wss://seyd-signal-flj7s44j4a-ew.a.run.app/ws}"
export ROBOT_ID="${ROBOT_ID:-seyd-sim-drone}"
RUN=examples/sim-drone/.run
KEY=examples/sim-drone/.robot.key
CLOUD="${SIGNAL_URL/#ws/http}"; CLOUD="${CLOUD%/ws}"
LABEL="io.seyd.$ROBOT_ID"
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
mkdir -p "$RUN"

# The pid we wrote, if it still is our own keeper and not a stranger's process.
keeper() {
  local pid; pid=$(cat "$RUN/pid" 2>/dev/null) || return 1
  ps -o command= -p "$pid" 2>/dev/null | grep -q "sim-drone/run.sh keep" && echo "$pid"
}

build() {
  cargo build --release --quiet --manifest-path examples/sim-drone/Cargo.toml --target-dir target
  # A copy, so that a later build does not pull the program from under it.
  cp -f target/release/sim-drone "$RUN/sim-drone.new" && mv -f "$RUN/sim-drone.new" "$RUN/sim-drone"
}

loaded() { [ -f "$PLIST" ] && launchctl print "gui/$UID/$LABEL" > /dev/null 2>&1; }

load() {
  : > "$RUN/log"
  launchctl bootstrap "gui/$UID" "$PLIST"
  for _ in $(seq 50); do keeper > /dev/null && return; sleep 0.1; done
  echo "it did not start; see $RUN/log" >&2; exit 1
}

halt() {
  local pid; pid=$(keeper) || pid=
  if loaded; then launchctl bootout "gui/$UID/$LABEL" || true; elif [ -n "$pid" ]; then kill "$pid"; fi
  if [ -n "$pid" ]; then for _ in $(seq 50); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done; fi
  for _ in $(seq 50); do loaded || break; sleep 0.1; done
  rm -f "$RUN/pid"
  [ -n "$pid" ]
}

case "${1:-}" in
  enrol)
    [ -n "${ENROL_TOKEN:-}" ] || { echo "set ENROL_TOKEN (from the console)" >&2; exit 2; }
    cargo build -p seydd --release --quiet
    CFG=$(mktemp -t sim-drone.XXXXXX); trap 'rm -f "$CFG"' EXIT
    printf '[agent]\nrobot_id = "%s"\nsignal_url = "%s"\ncredential_path = "%s"\n' \
      "$ROBOT_ID" "$SIGNAL_URL" "$PWD/$KEY" > "$CFG"
    ./target/release/seydd --config "$CFG" enrol --token "$ENROL_TOKEN" ;;
  start)
    if pid=$(keeper); then echo "already running (pid $pid)"; exit 0; fi
    build
    if [ -f "$PLIST" ]; then load; else
      set -m   # a process group of its own: closing the terminal leaves it running
      nohup "$PWD/examples/sim-drone/run.sh" keep > "$RUN/log" 2>&1 < /dev/null &
      echo $! > "$RUN/pid"
    fi
    echo "started $ROBOT_ID (pid $(cat "$RUN/pid"))"
    echo "fly it: $CLOUD/pilot/?robot=$ROBOT_ID" ;;
  autostart)
    [ "$(uname)" = Darwin ] || { echo "autostart is for macOS; elsewhere, run '$0 keep' from a service" >&2; exit 2; }
    if [ "${2:-on}" = off ]; then
      if loaded; then halt || true; echo "stopped"; fi
      rm -f "$PLIST"; echo "no longer starts at login"; exit 0
    fi
    [ -f "$KEY" ] || { echo "enrol this robot first: see the top of $0" >&2; exit 2; }
    build; halt || true
    mkdir -p "$(dirname "$PLIST")"
    # plutil writes the values, so that none of them has to be escaped here.
    plutil -create xml1 "$PLIST"
    put() { plutil -insert "$@" "$PLIST"; }
    put Label -string "$LABEL"
    put ProgramArguments -array
    for a in /bin/bash "$PWD/examples/sim-drone/run.sh" keep; do put ProgramArguments -string "$a" -append; done
    put EnvironmentVariables -dictionary
    put EnvironmentVariables.SIGNAL_URL -string "$SIGNAL_URL"
    put EnvironmentVariables.ROBOT_ID -string "$ROBOT_ID"
    put RunAtLoad -bool true
    put KeepAlive -bool true
    put ProcessType -string Interactive   # it draws and encodes 30 pictures a second
    put StandardOutPath -string "$PWD/$RUN/log"
    put StandardErrorPath -string "$PWD/$RUN/log"
    load
    echo "$ROBOT_ID is running (pid $(cat "$RUN/pid")) and starts at every login" ;;
  keep)   # used by start and autostart: starts the drone again if it ever ends by itself
    echo $$ > "$RUN/pid"
    child=
    trap 'kill "$child" 2>/dev/null; wait "$child" 2>/dev/null; exit 0' TERM INT
    trap '' HUP
    while :; do
      "$RUN/sim-drone" --credential "$KEY" & child=$!
      wait "$child" || true
      echo "sim-drone ended; again in 5 s"
      sleep 5 & child=$!; wait "$child" || true
    done ;;
  stop)
    if halt; then echo "stopped"; else echo "not running"; fi
    if [ -f "$PLIST" ]; then echo "starts again at the next login; 'autostart off' ends that"; fi ;;
  status)
    if pid=$(keeper); then echo "running (pid $pid)"; else echo "not running"; fi
    if [ -f "$PLIST" ]; then echo "starts at login"; fi
    curl -fsS -m 10 "$CLOUD/api/v1/robots" | ROBOT_ID="$ROBOT_ID" python3 -c '
import json, os, sys
r = next((r for r in json.load(sys.stdin)["robots"] if r["robot_id"] == os.environ["ROBOT_ID"]), None)
print("cloud:", "not listed" if not r else ("online" if r["online"] else "offline") + f", {len(r["sessions"])} visitor(s)")'
    echo "fly it: $CLOUD/pilot/?robot=$ROBOT_ID" ;;
  log) tail -n 60 -f "$RUN/log" ;;
  *) sed -n '4,20p' "$0"; exit 2 ;;
esac
