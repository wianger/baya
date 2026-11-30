#!/usr/bin/env bash
# Syncs Baya's embedded Moonlight streaming core (Java client + JNI +
# moonlight-common-c) from official upstream repositories while preserving
# Baya's minimal integration delta:
#   - 1-line R import rewrite in MediaCodecDecoderRenderer.java
#   - Baya's local BuildConfig.java and PreferenceConfiguration.java stubs
#   - Prebuilt/generated openssl & opus directories under jni/moonlight-core/
#
# Usage:
#   ./scripts/sync-moonlight.sh
#   MOONLIGHT_ANDROID_REF=v12.2 MOONLIGHT_COMMON_C_REF=master ./scripts/sync-moonlight.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
JAVA_DEST="$ROOT/app/android/app/src/main/java/com/limelight"
JNI_DEST="$ROOT/app/android/app/src/main/jni/moonlight-core"

MOONLIGHT_ANDROID_REPO="${MOONLIGHT_ANDROID_REPO:-https://github.com/moonlight-stream/moonlight-android.git}"
MOONLIGHT_ANDROID_REF="${MOONLIGHT_ANDROID_REF:-b48494cb96bff23d8886c4775cc4f39a1075495d}"
MOONLIGHT_COMMON_C_REPO="${MOONLIGHT_COMMON_C_REPO:-https://github.com/moonlight-stream/moonlight-common-c.git}"
# Leave empty to use the moonlight-common-c submodule pinned by moonlight-android,
# or set to a specific commit/tag/branch to track newer C core fixes.
MOONLIGHT_COMMON_C_REF="${MOONLIGHT_COMMON_C_REF:-ff760406382ab819c1d371e954ac6a3de4f9984a}"

# Upstream Java files from moonlight-android required by Baya's Moonlight.kt bridge.
# Baya-owned stubs NOT overwritten: BuildConfig.java, preferences/PreferenceConfiguration.java.
JAVA_FILES=(
  "LimeLog.java"
  "binding/audio/AndroidAudioRenderer.java"
  "binding/crypto/AndroidCryptoProvider.java"
  "binding/video/CrashListener.java"
  "binding/video/MediaCodecDecoderRenderer.java"
  "binding/video/MediaCodecHelper.java"
  "binding/video/PerfOverlayListener.java"
  "binding/video/VideoStats.java"
  "nvstream/ConnectionContext.java"
  "nvstream/NvConnection.java"
  "nvstream/NvConnectionListener.java"
  "nvstream/StreamConfiguration.java"
  "nvstream/av/ByteBufferDescriptor.java"
  "nvstream/av/audio/AudioRenderer.java"
  "nvstream/av/video/VideoDecoderRenderer.java"
  "nvstream/http/ComputerDetails.java"
  "nvstream/http/HostHttpResponseException.java"
  "nvstream/http/LimelightCryptoProvider.java"
  "nvstream/http/NvApp.java"
  "nvstream/http/NvHTTP.java"
  "nvstream/http/PairingManager.java"
  "nvstream/input/ControllerPacket.java"
  "nvstream/input/KeyboardPacket.java"
  "nvstream/input/MouseButtonPacket.java"
  "nvstream/jni/MoonBridge.java"
)

JNI_TOP_FILES=(
  "Android.mk"
  "callbacks.c"
  "controller_list.h"
  "controller_type.h"
  "minisdl.c"
  "minisdl.h"
  "simplejni.c"
  "usb_ids.h"
)

WORK="$(mktemp -d "${TMPDIR:-/tmp}/baya-sync-moonlight.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

echo "==> Fetching moonlight-android ($MOONLIGHT_ANDROID_REF)"
git init -q "$WORK/moonlight-android"
git -C "$WORK/moonlight-android" remote add origin "$MOONLIGHT_ANDROID_REPO"
git -C "$WORK/moonlight-android" fetch -q --depth 1 origin "$MOONLIGHT_ANDROID_REF"
git -C "$WORK/moonlight-android" checkout -q FETCH_HEAD
ANDROID_SHA="$(git -C "$WORK/moonlight-android" rev-parse HEAD)"

echo "==> Syncing ${#JAVA_FILES[@]} Java files from moonlight-android@$ANDROID_SHA"
for rel in "${JAVA_FILES[@]}"; do
  src="$WORK/moonlight-android/app/src/main/java/com/limelight/$rel"
  dst="$JAVA_DEST/$rel"
  if [[ ! -f "$src" ]]; then
    echo "error: upstream file missing: $rel" >&2
    exit 1
  fi
  mkdir -p "$(dirname "$dst")"
  cp "$src" "$dst"
done

# Apply Baya's single upstream delta: point R at dev.wianger.baya.R.
sed -i 's/^import com\.limelight\.R;$/import dev.wianger.baya.R;/' \
  "$JAVA_DEST/binding/video/MediaCodecDecoderRenderer.java"
if ! grep -q '^import dev\.wianger\.baya\.R;$' "$JAVA_DEST/binding/video/MediaCodecDecoderRenderer.java"; then
  echo "error: failed to patch R import in MediaCodecDecoderRenderer.java" >&2
  exit 1
fi

echo "==> Syncing JNI bridge files from moonlight-android@$ANDROID_SHA"
for name in "${JNI_TOP_FILES[@]}"; do
  cp "$WORK/moonlight-android/app/src/main/jni/moonlight-core/$name" "$JNI_DEST/$name"
done

# Resolve moonlight-common-c ref (explicit override or moonlight-android's submodule commit).
if [[ -z "$MOONLIGHT_COMMON_C_REF" ]]; then
  MOONLIGHT_COMMON_C_REF="$(git -C "$WORK/moonlight-android" ls-tree HEAD app/src/main/jni/moonlight-core/moonlight-common-c | awk '{print $3}')"
fi

echo "==> Fetching moonlight-common-c ($MOONLIGHT_COMMON_C_REF) with submodules"
git init -q "$WORK/moonlight-common-c"
git -C "$WORK/moonlight-common-c" remote add origin "$MOONLIGHT_COMMON_C_REPO"
git -C "$WORK/moonlight-common-c" fetch -q --depth 1 origin "$MOONLIGHT_COMMON_C_REF"
git -C "$WORK/moonlight-common-c" checkout -q FETCH_HEAD
git -C "$WORK/moonlight-common-c" submodule update --init --recursive --depth 1
COMMON_C_SHA="$(git -C "$WORK/moonlight-common-c" rev-parse HEAD)"

echo "==> Replacing jni/moonlight-core/moonlight-common-c ($COMMON_C_SHA)"
rm -rf "$JNI_DEST/moonlight-common-c"
mkdir -p "$JNI_DEST/moonlight-common-c"
# Copy everything except .git metadata
tar -C "$WORK/moonlight-common-c" --exclude='.git' --exclude='.gitmodules' --exclude='.github' -cf - . \
  | tar -C "$JNI_DEST/moonlight-common-c" -xf -

# Ensure newly added moonlight-common-c/src/*.c files (e.g. VideoFormats.c) are
# compiled by Android.mk when tracking a newer moonlight-common-c than moonlight-android.
if [[ -f "$JNI_DEST/moonlight-common-c/src/VideoFormats.c" ]] \
  && ! grep -q 'moonlight-common-c/src/VideoFormats\.c' "$JNI_DEST/Android.mk"; then
  sed -i 's|moonlight-common-c/src/VideoDepacketizer\.c \\|moonlight-common-c/src/VideoDepacketizer.c \\\n                   moonlight-common-c/src/VideoFormats.c \\|' \
    "$JNI_DEST/Android.mk"
fi

cat > "$JNI_DEST/UPSTREAM.json" <<JSON
{
  "moonlightAndroid": {
    "repo": "$MOONLIGHT_ANDROID_REPO",
    "commit": "$ANDROID_SHA"
  },
  "moonlightCommonC": {
    "repo": "$MOONLIGHT_COMMON_C_REPO",
    "commit": "$COMMON_C_SHA"
  },
  "bayaPatches": [
    "java/com/limelight/binding/video/MediaCodecDecoderRenderer.java: import dev.wianger.baya.R",
    "java/com/limelight/BuildConfig.java: Baya minimal stub",
    "java/com/limelight/preferences/PreferenceConfiguration.java: Baya stream settings stub",
    "jni/moonlight-core/Android.mk: include VideoFormats.c when present"
  ]
}
JSON

echo "==> Done. Recorded upstream pins in $JNI_DEST/UPSTREAM.json"
