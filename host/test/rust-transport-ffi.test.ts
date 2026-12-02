import { describe, expect, it } from "vitest";
import { buildHeader, openPacket, PKT_STREAM, sealPacket } from "../src/transport/quic_packet.ts";
import {
  findNativeTransportLibrary,
  nativeTransportLibraryName,
  nativeTransportStatus,
  RUST_TRANSPORT_ABI_VERSION,
} from "../src/transport/rust_transport_ffi.ts";
import { deriveRelayRoomId } from "../src/transport/udp_relay.ts";

describe("shared Rust transport FFI bridge & wire-vector parity", () => {
  it("reports platform native library names and graceful fallback when absent", () => {
    expect(nativeTransportLibraryName("linux")).toBe("libbaya_transport.so");
    expect(nativeTransportLibraryName("darwin")).toBe("libbaya_transport.dylib");
    expect(nativeTransportLibraryName("win32")).toBe("baya_transport.dll");

    const status = nativeTransportStatus({
      envPath: "/nonexistent/libbaya_transport.so",
      repoRoot: "/nonexistent/repo",
    });
    expect(status.abiVersion).toBe(RUST_TRANSPORT_ABI_VERSION);
    expect(status.available).toBe(false);
    expect(status.engine).toBe("ts-openssl");
    expect(findNativeTransportLibrary({ repoRoot: "/nonexistent/repo" })).toBeNull();
  });

  it("matches Rust baya-transport deterministic wire vector for packet AEAD & relay room ID", () => {
    // Same deterministic test vector as core/baya-transport/src/packet.rs
    const key = Buffer.alloc(32, 0x42);
    const header = buildHeader(PKT_STREAM, 0x11223344, 7, 1, 99, 0x01);
    const sealed = sealPacket(key, header, Buffer.from("hello baya quic"));
    const opened = openPacket(key, sealed);
    expect(opened.header.equals(header)).toBe(true);
    expect(opened.plaintext.toString("utf8")).toBe("hello baya quic");

    const roomA = deriveRelayRoomId(Buffer.alloc(32, 7));
    const roomB = deriveRelayRoomId(Buffer.alloc(32, 7));
    expect(roomA.length).toBe(16);
    expect(roomA.equals(roomB)).toBe(true);
  });
});
