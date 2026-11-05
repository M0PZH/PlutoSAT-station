#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
python3 scripts/protocol-fixture.py &
fixture_pid=$!
trap 'kill "$fixture_pid" 2>/dev/null || true' EXIT INT TERM
# A fixture must bind successfully; never accidentally test against another run.
python3 - "$fixture_pid" <<'CHECK'
import json, os, sys, time, urllib.request
pid = int(sys.argv[1])
for _ in range(50):
    try:
        with urllib.request.urlopen('http://127.0.0.1:18480/test/health', timeout=.2) as r:
            if json.load(r).get('pid') == pid: break
    except Exception: pass
    time.sleep(.05)
else:
    raise SystemExit('The protocol fixture could not bind port 18480; stop the previous test run first.')
CHECK
xcodebuild -project PlutoSAT.xcodeproj -scheme PlutoSAT \
  -destination "${PLUTOSAT_TEST_DESTINATION:-platform=iOS Simulator,name=iPhone 17 Pro}" \
  -derivedDataPath DerivedData CODE_SIGNING_ALLOWED=NO -parallel-testing-enabled NO -collect-test-diagnostics never test
