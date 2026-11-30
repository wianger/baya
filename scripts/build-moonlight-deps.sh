#!/usr/bin/env bash
# Rebuilds the arm64-v8a static libraries (libcrypto.a and libopus.a) vendored
# under app/android/app/src/main/jni/moonlight-core/ from official upstream
# Corresponding Source tarballs (GPL-3.0 §6 compliance).
#
# Requirements:
#   - ANDROID_NDK_HOME (or ANDROID_NDK_ROOT) pointing to Android NDK r27+
#   - curl, tar, perl, make, cmake, ninja (Linux/macOS host)
#
# Usage:
#   ANDROID_NDK_HOME=/path/to/ndk ./scripts/build-moonlight-deps.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
JNI_ROOT="$ROOT/app/android/app/src/main/jni/moonlight-core"

NDK="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [[ -z "$NDK" || ! -d "$NDK" ]]; then
  echo "error: set ANDROID_NDK_HOME to an installed Android NDK directory." >&2
  exit 1
fi

API_LEVEL="${ANDROID_API_LEVEL:-34}"
OPENSSL_VERSION="${OPENSSL_VERSION:-4.0.2}"
OPENSSL_SHA256="${OPENSSL_SHA256:-736b467530f916737b7031310ccb21d8218c6229e61e8e160cd1d3458cd543a8}"
OPUS_VERSION="${OPUS_VERSION:-1.5.2}"
OPUS_SHA256="${OPUS_SHA256:-65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1}"

HOST_OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "$HOST_OS" in
  linux)  HOST_TAG="linux-x86_64" ;;
  darwin) HOST_TAG="darwin-x86_64" ;;
  *)
    echo "error: unsupported host OS '$HOST_OS' (run on Linux or macOS)." >&2
    exit 1
    ;;
esac

TOOLCHAIN="$NDK/toolchains/llvm/prebuilt/$HOST_TAG"
if [[ ! -d "$TOOLCHAIN" ]]; then
  echo "error: NDK LLVM toolchain not found at $TOOLCHAIN" >&2
  exit 1
fi

JOBS="$(getconf _NPROCESSORS_ONLN 2>/dev/null || nproc 2>/dev/null || echo 4)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/baya-moonlight-deps.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

echo "==> Building OpenSSL $OPENSSL_VERSION (arm64-v8a, API $API_LEVEL)"
OPENSSL_URL="https://github.com/openssl/openssl/releases/download/openssl-${OPENSSL_VERSION}/openssl-${OPENSSL_VERSION}.tar.gz"
curl -fsSL "$OPENSSL_URL" -o "$WORK/openssl.tar.gz"
if [[ -n "${OPENSSL_SHA256:-}" ]]; then
  echo "${OPENSSL_SHA256}  $WORK/openssl.tar.gz" | sha256sum -c -
fi
tar -xzf "$WORK/openssl.tar.gz" -C "$WORK"
(
  cd "$WORK/openssl-${OPENSSL_VERSION}"
  export ANDROID_NDK_ROOT="$NDK"
  export PATH="$TOOLCHAIN/bin:$PATH"
  ./Configure android-arm64 \
    "-D__ANDROID_API__=${API_LEVEL}" \
    no-shared no-tests no-ui-console no-stdio
  make -j"$JOBS" build_generated libcrypto.a
  install -Dm644 libcrypto.a "$JNI_ROOT/openssl/arm64-v8a/libcrypto.a"
  rm -rf "$JNI_ROOT/openssl/include/openssl"
  mkdir -p "$JNI_ROOT/openssl/include"
  cp -R include/openssl "$JNI_ROOT/openssl/include/"
)

echo "==> Building Opus $OPUS_VERSION (arm64-v8a, API $API_LEVEL)"
OPUS_URL="https://downloads.xiph.org/releases/opus/opus-${OPUS_VERSION}.tar.gz"
curl -fsSL "$OPUS_URL" -o "$WORK/opus.tar.gz"
if [[ -n "${OPUS_SHA256:-}" ]]; then
  echo "${OPUS_SHA256}  $WORK/opus.tar.gz" | sha256sum -c -
fi
tar -xzf "$WORK/opus.tar.gz" -C "$WORK"
cmake -S "$WORK/opus-${OPUS_VERSION}" -B "$WORK/opus-build" \
  -G Ninja \
  -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI=arm64-v8a \
  -DANDROID_PLATFORM="android-${API_LEVEL}" \
  -DCMAKE_BUILD_TYPE=Release \
  -DBUILD_SHARED_LIBS=OFF \
  -DOPUS_BUILD_PROGRAMS=OFF \
  -DOPUS_BUILD_TESTING=OFF
cmake --build "$WORK/opus-build" -j"$JOBS"
install -Dm644 "$WORK/opus-build/libopus.a" "$JNI_ROOT/opus/arm64-v8a/libopus.a"

echo "==> Done. Updated static libraries under $JNI_ROOT"
