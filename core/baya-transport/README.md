# `baya-transport` — Shared Rust Transport Kernel

Shared native transport engine for Baya Host and Baya App:

- **RFC 9000 IETF QUIC (`quinn` + `rustls` / `ring`)**: `src/quic_endpoint.rs` provides a real bidirectional TLS 1.3 QUIC server & client endpoint (`ALPN = "baya-quic/2"`) with certificate pinning for next-generation native transport.
- **Wire-Compatible BayaQUIC v2 Engine**:
  - `src/packet.rs`: ChaCha20-Poly1305 packet `seal_packet` / `open_packet` + HKDF-SHA256 `derive_relay_room_id` & `derive_zero_rtt_keys` (byte-for-byte compatible with Host TypeScript and App Dart).
  - `src/congestion.rs`: BBRv2-style BDP congestion control + RFC 8899 PLPMTUD probe ladder (`1200 -> 1350 -> 1440`).
  - `src/replay.rs`: RFC 6479 64-packet sliding anti-replay window.
- **Stable C-ABI FFI (`ABI v2`)**: `src/ffi.rs` + `include/baya_transport.h`, consumed by:
  - App: `app/lib/data/transport/rust_transport_ffi.dart` (`dart:ffi` with automatic pure-Dart fallback).
  - Host: `host/src/transport/rust_transport_ffi.ts`.

## Build & Test

```bash
cd core/baya-transport
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

### Android `arm64-v8a` Cross-Compilation (Optional)

```bash
cargo ndk -t arm64-v8a -o ../../app/android/app/src/main/jniLibs build --release
```
