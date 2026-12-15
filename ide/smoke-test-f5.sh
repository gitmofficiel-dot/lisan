#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# اختبار دخاني لتشغيل وتصحيح F5 / Ctrl+F5 داخل استوديو لسان المبني (Lisan Studio IDE)
# الاستخدام:
#   ./ide/smoke-test-f5.sh --ide-dir /path/to/Lisan-Studio
# ==============================================================================

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IDE_DIR=""
TIMEOUT_SECS=60

while [[ $# -gt 0 ]]; do
  case "$1" in
    --ide-dir) IDE_DIR="$2"; shift 2 ;;
    --timeout) TIMEOUT_SECS="$2"; shift 2 ;;
    *) echo "خيار غير معروف: $1"; exit 2 ;;
  esac
done

if [[ -z "$IDE_DIR" ]]; then
  echo "الاستخدام: $0 --ide-dir <مجلد_استوديو_لسان_المبني> [--timeout 60]"
  exit 2
fi

CODIUM_BIN="$IDE_DIR/codium"
EXT_DIR_BUILT="$IDE_DIR/resources/app/extensions/lisan-arabic-lang"

if [[ ! -x "$CODIUM_BIN" ]]; then
  echo "لم يتم العثور على الملف التنفيذي للمحرر: $CODIUM_BIN"
  exit 1
fi
if [[ ! -d "$EXT_DIR_BUILT" ]]; then
  echo "لم يتم العثور على إضافة لسان المدمجة داخل المحرر: $EXT_DIR_BUILT"
  exit 1
fi

TMP_DIR="$(mktemp -d -t lisan-ide-f5-smoke-XXXXXX)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

WS_DIR="$TMP_DIR/workspace"
UD_DIR="$TMP_DIR/user-data"
EX_DIR="$TMP_DIR/extensions"
LOG_FILE="$TMP_DIR/smoke.log"
mkdir -p "$WS_DIR" "$UD_DIR/User" "$EX_DIR"

if [[ -f "$REPO_ROOT/ide/default-settings.json" ]]; then
  cp "$REPO_ROOT/ide/default-settings.json" "$UD_DIR/User/settings.json"
fi

RUNNER_CMD=()
if [[ -z "${DISPLAY:-}" ]]; then
  if command -v xvfb-run >/dev/null 2>&1; then
    RUNNER_CMD=(xvfb-run -a)
  else
    echo "لا يوجد DISPLAY ولا يتوفر xvfb-run لتشغيل المحرر بدون شاشة."
    exit 1
  fi
fi

export LISAN_SMOKE_WS="$WS_DIR"
export LISAN_SMOKE_LOG="$LOG_FILE"

set +e
timeout -k 5 "$TIMEOUT_SECS" "${RUNNER_CMD[@]}" "$CODIUM_BIN" \
  "$WS_DIR" \
  --no-sandbox \
  --disable-gpu \
  --disable-updates \
  --skip-welcome \
  --skip-release-notes \
  --disable-workspace-trust \
  --user-data-dir="$UD_DIR" \
  --extensions-dir="$EX_DIR" \
  --extensionDevelopmentPath="$EXT_DIR_BUILT" \
  --extensionTestsPath="$REPO_ROOT/ide/smoke-test-f5-runner.js" \
  > "$TMP_DIR/electron.log" 2>&1
STATUS=$?
set -e

if [[ -f "$LOG_FILE" ]]; then
  cat "$LOG_FILE"
fi

if [[ "$STATUS" -ne 0 ]]; then
  echo "فشل الاختبار الدخاني (رمز الخروج: $STATUS). آخر سطور سجل Electron:" >&2
  tail -n 30 "$TMP_DIR/electron.log" >&2 || true
  exit "$STATUS"
fi
