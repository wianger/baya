/**
 * Optional native bridge metadata & discovery for Baya's shared Rust transport
 * kernel (`core/baya-transport`, compiled as `libbaya_transport.{so,dylib,dll}`).
 *
 * Host runs pure-Node/OpenSSL (`node:crypto`) by default and detects a locally
 * compiled Rust transport library via `BAYA_TRANSPORT_LIB` or the monorepo
 * `core/baya-transport/target/release` directory for FFI / Quinn integration.
 */
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const RUST_TRANSPORT_ABI_VERSION = 2;

export interface NativeTransportStatus {
  available: boolean;
  abiVersion: number;
  libraryPath: string | null;
  engine: "rust-ffi" | "ts-openssl";
}

export function nativeTransportLibraryName(platform: NodeJS.Platform = process.platform): string {
  if (platform === "win32") return "baya_transport.dll";
  if (platform === "darwin") return "libbaya_transport.dylib";
  return "libbaya_transport.so";
}

/**
 * Searches `BAYA_TRANSPORT_LIB` and the local `core/baya-transport/target/`
 * build outputs for a compiled `baya-transport` cdylib.
 */
export function findNativeTransportLibrary(options?: {
  envPath?: string;
  repoRoot?: string;
  platform?: NodeJS.Platform;
}): string | null {
  const fromEnv = options?.envPath ?? process.env["BAYA_TRANSPORT_LIB"];
  if (fromEnv && existsSync(fromEnv)) return resolve(fromEnv);

  const libName = nativeTransportLibraryName(options?.platform);
  const root =
    options?.repoRoot ?? resolve(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
  const candidates = [
    join(root, "core", "baya-transport", "target", "release", libName),
    join(root, "core", "baya-transport", "target", "debug", libName),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  return null;
}

export function nativeTransportStatus(options?: {
  envPath?: string;
  repoRoot?: string;
}): NativeTransportStatus {
  const libraryPath = findNativeTransportLibrary(options);
  return {
    available: libraryPath !== null,
    abiVersion: RUST_TRANSPORT_ABI_VERSION,
    libraryPath,
    engine: libraryPath ? "rust-ffi" : "ts-openssl",
  };
}
