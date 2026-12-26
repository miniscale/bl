#!/usr/bin/env bash
# Run the actual workflow steps offline. Each gh call consumes one mock reply.
set -euo pipefail
cd "$(dirname "$0")/.."

step() {
  awk -v name="$2" '
    $0 == "      - name: " name { found = 1 }
    found && $0 == "        run: |" { body = 1; next }
    body && /^          / { print substr($0, 11); next }
    body && NF { exit }
    END { if (!body) exit 1 }
  ' ".github/workflows/$1.yml"
}
dispatch=$(step prepare 'Dispatch and monitor the exact release run')
validate=$(step release 'Reject stale or unrelated dispatches')

export GITHUB_REPOSITORY=offline/example GITHUB_SERVER_URL=https://example.invalid
export GITHUB_SHA=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa GITHUB_RUN_ID=11
export API="repos/$GITHUB_REPOSITORY" TARGET="$GITHUB_SHA" PARENT="$GITHUB_RUN_ID"

gh() {
  local call reply
  case "$*" in
    "api -X POST $API/actions/workflows/release.yml/dispatches "*"-f ref=main -f inputs[target]=$GITHUB_SHA -f inputs[parent]=$GITHUB_RUN_ID --jq .workflow_run_id") call=dispatch ;;
    "api $API/actions/runs/22 --jq "*) call=get ;;
    "api -X POST $API/actions/runs/22/cancel --silent") echo '@cancel' >&2; return 0 ;;
    "api $API/actions/runs/11 --jq "*) call=parent ;;
    "api $API --jq .visibility") call=visibility ;;
    *) echo "@unexpected: $*" >&2; return 1 ;;
  esac
  echo "@$call" >&2
  read -r reply || { echo '@missing-reply' >&2; return 1; }
  if [[ $reply == 404 ]]; then echo 'gh: Not Found (HTTP 404)' >&2; return 1; fi
  echo "$reply"
}

sleep() {
  echo "@+$1"
  if [[ ${EXPIRE:-0} == 1 ]]; then SECONDS=7200; fi
}

check() {
  local name=$1 script=$2 replies=$3 expected=$4 calls=$5 message=${6:-}
  local log trace code=0
  log=$(bash --noprofile --norc -eo pipefail -c "$(declare -f gh sleep)
$script" <<< "${replies// /$'\n'}" 2>&1) || code=$?
  trace=$(awk '/^@/ { printf "%s%s", sep, substr($0, 2); sep=" " }' <<< "$log")
  if [[ $code != "$expected" || $trace != "$calls" || $log != *"$message"* ]]; then
    printf 'FAIL: %s (exit %s, calls: %s)\n%s\n' "$name" "$code" "$trace" "$log" >&2
    exit 1
  fi
  echo "PASS: $name"
}

check 'first read 404' "$dispatch" '22 404 pending success' 0 'dispatch get +2 get +30 get' '::warning::'
check 'reset after recovery' "$dispatch" '22 404 404 pending 404 success' 0 'dispatch get +2 get +4 get +30 get +2 get'
check 'persistent 404' "$dispatch" '22 404 404 404 404 404' 1 'dispatch get +2 get +4 get +8 get +16 get cancel' '5 consecutive'
check 'invalid run ID' "$dispatch" null 1 'dispatch' 'workflow_run_id'
check 'failed dispatch' "$dispatch" 404 1 'dispatch' 'Not Found'
check 'worker failure' "$dispatch" '22 failure' 1 'dispatch get' 'ended: failure'
EXPIRE=1 check 'timeout' "$dispatch" '22 pending' 1 'dispatch get +30 cancel' 'window expired'

parent="push:.github/workflows/prepare.yml:main:$GITHUB_SHA:in_progress"
check 'valid parent' "$validate" "$parent public" 0 'parent visibility'
PARENT=bad check 'invalid parent ID' "$validate" '' 1 '' 'Invalid prepare run ID'
TARGET=old check 'stale commit' "$validate" '' 1 '' 'Target commit differs'
check 'unreadable parent' "$validate" 404 1 'parent' 'Cannot read prepare run'
check 'unrelated workflow' "$validate" "${parent/prepare/other}" 1 'parent' 'not a prepare.yml push'
check 'completed parent' "$validate" "${parent/in_progress/completed}" 1 'parent' 'not in progress'
check 'private repository' "$validate" "$parent private" 1 'parent visibility' 'not public'
check 'unknown visibility' "$validate" "$parent 404" 1 'parent visibility' 'Cannot read repository visibility'
