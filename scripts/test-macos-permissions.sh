#!/usr/bin/env bash
# Does what a person's first recording does, with macOS's real permissions and a real
# input: asked, refused and allowed. It changes the computer's permissions, so it
# refuses to run anywhere but on a GitHub build machine.
#
#   scripts/test-macos-permissions.sh <panel app> <bundle id> <output folder>
#
# <panel app> is the panel's own .app in a test build (the app itself where the panel is
# the whole program) and <bundle id> that build's id. macOS starts it as it starts the
# real one, so permissions are asked for in the same app's name.
set -uo pipefail
[[ ${GITHUB_ACTIONS:-} == true ]] || { echo "this changes permissions: build machines only" >&2; exit 2; }
PANEL_APP="$(cd "${1:?usage: test-macos-permissions.sh <panel app> <bundle id> <output folder>}" && pwd)"
ID="${2:?bundle id}"
mkdir -p "${3:?output folder}"
OUT="$(cd "$3" && pwd)"
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
mkdir -p "$WORK/home/Desktop"
xcrun swiftc -suppress-warnings -o "$WORK/tool" "$HERE/test-macos-recorder.swift" || exit 1

USER_TCC="$HOME/Library/Application Support/com.apple.TCC/TCC.db"
SYSTEM_TCC="/Library/Application Support/com.apple.TCC/TCC.db"
FAILURES=0
PID=

say() { echo "$*" | tee -a "$OUT/permissions.txt"; }
ok() { say "  ok    $1"; }
bad() { say "  FAIL  $1"; FAILURES=$((FAILURES + 1)); }
check() { local what="$1"; shift; if "$@"; then ok "$what"; else bad "$what"; fi; }
post() { "$WORK/tool" post "$ID.$1" "$2"; }
alive() { [[ -n $PID ]] && kill -0 "$PID" 2>/dev/null; }
heard() { grep -q -- "$1" "$LOG"; }
shot() { screencapture -x "$OUT/$1.png" || true; }

# start <name for its log>
start() {
  LOG="$OUT/panel-$1.txt"
  : >"$LOG"
  open -g -n "$PANEL_APP" --stdout "$LOG" --stderr "$LOG" \
    --env CFFIXED_USER_HOME="$WORK/home" --env BLANKR_TEST_PASTEBOARD=blankr-test-board \
    --env BLANKR_TEST_MICROPHONE=real --args --show recorder
  PID=
  for _ in $(seq 1 40); do
    PID="$(pgrep -f "$PANEL_APP/Contents/MacOS/" | head -1)"
    [[ -n $PID ]] && break
    sleep 0.5
  done
  sleep 3
  check "the panel starts ($1)" alive
}
stop() {
  post quitPanel update
  for _ in $(seq 1 40); do alive || break; sleep 0.5; done
  if alive; then bad "the panel quits when asked"; kill -9 "$PID"; fi
  PID=
  # A request left on the screen would cover what comes next.
  killall UserNotificationCenter 2>/dev/null || true
}
# permit <database> <service> <0 refused | 2 allowed>, for the app's identifier and for the
# one with ".panel" on the end (the panel's up to 2.2.0).
permit() {
  local as=() client
  [[ $1 == "$SYSTEM_TCC" ]] && as=(sudo)
  for client in "$ID" "$ID.panel"; do
    ${as[@]+"${as[@]}"} sqlite3 "$1" "INSERT OR REPLACE INTO access
      (service, client, client_type, auth_value, auth_reason, auth_version, indirect_object_identifier, flags)
      VALUES ('$2', '$client', 0, $3, 4, 1, 'UNUSED', 0)" || { bad "the machine's permissions can be set"; return 1; }
  done
  ${as[@]+"${as[@]}"} killall tccd 2>/dev/null || true
  sleep 2
}

say "Microphone, not asked yet"
for client in "$ID" "$ID.panel"; do tccutil reset Microphone "$client" >/dev/null 2>&1 || true; done
start ask
post testCapture kind:audio
post testCapture record
sleep 8
shot microphone-asked
check "the panel is still running while macOS asks" alive
/usr/bin/log show --last 1m --info --debug --predicate 'process == "tccd"' 2>/dev/null |
  grep -iE "microphone|AUTHREQ" >"$OUT/tccd-microphone.txt" || true
say "  note  asked in the name of: $(grep -o 'subject=[^, ]*' "$OUT/tccd-microphone.txt" | sort -u | tr '\n' ' ')"
check "macOS was asked about the microphone" test -s "$OUT/tccd-microphone.txt"
if grep -q "without NSMicrophoneUsageDescription" "$OUT/tccd-microphone.txt"; then
  bad "the app says why it needs the microphone"
else
  ok "the app says why it needs the microphone"
fi
stop

say "Microphone, refused"
if permit "$USER_TCC" kTCCServiceMicrophone 0; then
  start refused
  post testCapture kind:audio
  post testCapture record
  sleep 3
  shot microphone-refused
  check "the panel is still running" alive
  check "and explains the permission" heard "MicrophonePermission"
  stop
fi

say "Microphone, allowed"
if ! system_profiler SPAudioDataType | grep -q "Input Channels"; then
  say "  note  this machine has no input; adding a virtual one (BlackHole)"
  brew install --cask blackhole-2ch >"$OUT/blackhole.txt" 2>&1 || true
  sudo killall coreaudiod || true
  sleep 10
fi
system_profiler SPAudioDataType >"$OUT/audio-devices.txt"
check "the machine has an input to record" grep -q "Input Channels" "$OUT/audio-devices.txt"
sounds() { find "$WORK/home/Desktop" -name '* audio *.m4a' | wc -l | tr -d ' '; }
now() { perl -MTime::HiRes=time -e 'printf "%.2f", time'; }
if permit "$USER_TCC" kTCCServiceMicrophone 2; then
  start allowed
  post testCapture kind:audio
  began=$(now)
  post testCapture record
  sleep 5
  post testCapture show
  shot microphone-recording
  check "the panel is still running while it records" alive
  check "the input's sound arrives" heard "recorder: Started"
  paused=$(now)
  post testCapture pause
  sleep 2
  resumed=$(now)
  post testCapture pause
  sleep 3
  ended=$(now)
  post testCapture stop
  sleep 6
  check "the panel is still running afterwards" alive
  check "one sound file is saved" test "$(sounds)" = 1
  file="$(find "$WORK/home/Desktop" -name '* audio *.m4a' | head -1)"
  if [[ -n $file ]]; then
    seconds="$(afinfo "$file" | awk '/estimated duration/ { print $3 }')"
    expected="$(awk "BEGIN { printf \"%.1f\", ($ended - $began) - ($resumed - $paused) }")"
    say "  note  ${seconds}s of about ${expected}s, $(stat -f %z "$file") bytes"
    check "its length is the time recorded, without the pause" \
      awk -v s="$seconds" -v e="$expected" 'BEGIN { exit !(s > e - 2.5 && s < e + 0.7) }'
    cp "$file" "$OUT/recorded.m4a"
  fi
  # Again, ending the panel in the middle: the next start saves it.
  post testCapture record
  sleep 6
  kill -9 "$PID"
  sleep 1
  start recovered
  sleep 3
  check "a cut off recording is saved at the next start" test "$(sounds)" = 2
  # The rest of the panel, started the same way.
  for tab in notes clipboard system other recorder; do
    post showPanel "$tab"
    sleep 3
    check "the $tab tab opens" alive
  done
  # Quitting in the middle of a recording saves it first.
  post testCapture record
  sleep 5
  stop
  check "quitting while recording saves the sound" test "$(sounds)" = 3
  start after-quit
  post testCapture kind:screen
  stop
fi

say "Screen recording, refused"
if permit "$SYSTEM_TCC" kTCCServiceScreenCapture 0; then
  start screen-refused
  post testCapture kind:screen
  post testCapture record
  sleep 4
  post testCapture show
  shot screen-refused
  check "the panel is still running" alive
  check "and explains the permission" heard "notice Some(Permission)"
  stop
fi

say "Screen recording, not asked yet"
for client in "$ID" "$ID.panel"; do sudo tccutil reset ScreenCapture "$client" >/dev/null 2>&1 || true; done
start screen-ask
post testCapture kind:screen
post testCapture record
sleep 6
shot screen-asked
check "the panel is still running while macOS asks" alive
stop

reports="$(find "$HOME/Library/Logs/DiagnosticReports" -name "$(basename "$PANEL_APP"/Contents/MacOS/*)*" 2>/dev/null)"
if [[ -n $reports ]]; then
  while IFS= read -r report; do cp "$report" "$OUT/"; done <<<"$reports"
  bad "no crash reports"
else
  ok "no crash reports"
fi
say "$FAILURES check(s) failed"
[[ $FAILURES == 0 ]]
