#!/usr/bin/env bash
# Run the iOS app's unit and UI tests in a simulator of this run's own, which
# is deleted again (run on a Mac with Xcode and XcodeGen).
#
#   scripts/test-ios.sh
#   CODE_SIGNING_ALLOWED=NO scripts/test-ios.sh   # without ad-hoc signing
#
# Exits with xcodebuild's code; the last line gives the test counts.
set -euo pipefail

cd "$(dirname "$0")/.."
command -v xcodegen >/dev/null || { echo "test-ios.sh needs XcodeGen" >&2; exit 1; }

PROFILE=dev scripts/build-ios-core.sh
(cd ios && xcodegen generate)

work="$(mktemp -d "${TMPDIR:-/tmp}/hidcast-ios.XXXXXX")"
udid=""
cleanup() {
    if [ -n "$udid" ]; then
        xcrun simctl shutdown "$udid" 2>/dev/null || true
        xcrun simctl delete "$udid" || echo "could not delete simulator $udid" >&2
    fi
    rm -rf "$work"
}
trap cleanup EXIT

# A run that was killed never reached its cleanup: delete the simulators of
# runs that are gone (the name ends in the run's process ID).
xcrun simctl list devices |
    sed -n 's/^ *hidcast-test-\([0-9]*\) (\([0-9A-F-]*\)).*/\1 \2/p' |
    while read -r pid old; do
        if ! kill -0 "$pid" 2>/dev/null; then
            xcrun simctl shutdown "$old" 2>/dev/null || true
            xcrun simctl delete "$old" || true
        fi
    done

udid="$(xcrun simctl create "hidcast-test-$$" "${SIMULATOR:-iPhone 17}")"
echo "Simulator $udid"

status=0
xcodebuild test -project ios/HIDCast.xcodeproj -scheme HIDCast \
    -destination "platform=iOS Simulator,id=$udid" \
    -derivedDataPath "$work/dd" -resultBundlePath "$work/result.xcresult" \
    CODE_SIGNING_ALLOWED="${CODE_SIGNING_ALLOWED:-YES}" -retry-tests-on-failure -quiet || status=$?

xcrun xcresulttool get test-results summary --path "$work/result.xcresult" | python3 -c '
import json, sys
r = json.load(sys.stdin)
for f in r.get("testFailures", []):
    print("FAILED:", f.get("testName"), "-", f.get("failureText"))
print("iOS tests: {} total, {} passed, {} failed, {} skipped".format(
    r["totalTestCount"], r["passedTests"], r["failedTests"], r["skippedTests"]))
'
exit "$status"
