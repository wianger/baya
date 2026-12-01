/**
 * Multi-path endpoint discovery & optional VPN-free HTTPS/WSS tunnel support
 * (`cloudflared` quick tunnel or custom `BAYA_TUNNEL_URL` / `~/.baya/tunnel.json`).
 *
 * Every byte carried over LAN, Tailscale, or a VPN-free tunnel remains
 * end-to-end encrypted with Noise_IK / Noise_IKpq (X25519 + ML-KEM-768),
 * so intermediate relays or tunnels never see plaintext.
 */
import { type ChildProcess, spawn } from "node:child_process";
import { existsSync, readFileSync, rmSync } from "node:fs";
import { networkInterfaces } from "node:os";
import { join } from "node:path";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME, ensureBayaHome } from "../config.ts";
import { type HostLabel, hostLabel } from "../tailnet/pairing_server.ts";
import { publicQuicEndpoint } from "./quic_server.ts";
import { readRelayUrl } from "./udp_relay.ts";

const TUNNEL_FILE = (home = BAYA_HOME) => join(home, "tunnel.json");

function isTailscaleIpv4(ip: string): boolean {
  const parts = ip.split(".").map(Number);
  return parts.length === 4 && parts[0] === 100 && (parts[1] ?? 0) >= 64 && (parts[1] ?? 0) <= 127;
}

function isPrivateLanIpv4(ip: string): boolean {
  if (isTailscaleIpv4(ip)) return false;
  const parts = ip.split(".").map(Number);
  if (parts.length !== 4) return false;
  const [a, b] = parts;
  if (a === 10) return true;
  if (a === 192 && b === 168) return true;
  if (a === 172 && (b ?? 0) >= 16 && (b ?? 0) <= 31) return true;
  return false;
}

function normalizeDirectUrl(baseUrl: string, label: HostLabel): string | null {
  const trimmed = baseUrl.trim().replace(/\/+$/u, "");
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
    if (parsed.pathname.endsWith("/direct")) return parsed.toString();
    return `${trimmed}/baya-pair/${label}/direct`;
  } catch {
    return null;
  }
}

/** Discovers local private LAN IPv4 direct WebSocket endpoints for fast Wi-Fi reachability. */
export function lanDirectEndpoints(port: number, label: HostLabel = hostLabel()): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const ifaces = networkInterfaces();
  for (const entries of Object.values(ifaces)) {
    for (const info of entries ?? []) {
      if (info.family !== "IPv4" || info.internal) continue;
      if (!isPrivateLanIpv4(info.address)) continue;
      const url = `http://${info.address}:${port}/baya-pair/${label}/direct`;
      if (!seen.has(url)) {
        seen.add(url);
        out.push(url);
      }
    }
  }
  return out;
}

/** Reads an active VPN-free tunnel base URL from `BAYA_TUNNEL_URL` or `~/.baya/tunnel.json`. */
export function readTunnelUrl(bayaHome = BAYA_HOME): string | null {
  const envUrl = process.env["BAYA_TUNNEL_URL"]?.trim();
  if (envUrl) return envUrl;
  try {
    const file = TUNNEL_FILE(bayaHome);
    if (!existsSync(file)) return null;
    const data = JSON.parse(readFileSync(file, "utf8")) as { url?: unknown };
    return typeof data.url === "string" && data.url.trim() ? data.url.trim() : null;
  } catch {
    return null;
  }
}

/** Persists or clears the active VPN-free tunnel URL in `~/.baya/tunnel.json`. */
export function saveTunnelUrl(url: string | null, bayaHome = BAYA_HOME): void {
  const file = TUNNEL_FILE(bayaHome);
  if (!url) {
    rmSync(file, { force: true });
    return;
  }
  if (bayaHome === BAYA_HOME) ensureBayaHome();
  writeFileAtomicSync(
    file,
    `${JSON.stringify({ url, updatedAt: new Date().toISOString() }, null, 2)}\n`,
    0o600,
  );
}

/** Discovers direct UDP/QUIC endpoints on LAN and Tailscale IPv4 interfaces. */
export function quicDirectEndpoints(udpPort: number): string[] {
  if (!Number.isInteger(udpPort) || udpPort <= 0 || udpPort > 65535) return [];
  const lan: string[] = [];
  const tailscale: string[] = [];
  const seen = new Set<string>();
  const ifaces = networkInterfaces();
  for (const entries of Object.values(ifaces)) {
    for (const info of entries ?? []) {
      if (info.family !== "IPv4" || info.internal) continue;
      if (isPrivateLanIpv4(info.address)) {
        const url = `quic://${info.address}:${udpPort}`;
        if (!seen.has(url)) {
          seen.add(url);
          lan.push(url);
        }
      } else if (isTailscaleIpv4(info.address)) {
        const url = `quic://${info.address}:${udpPort}`;
        if (!seen.has(url)) {
          seen.add(url);
          tailscale.push(url);
        }
      }
    }
  }
  return [...lan, ...tailscale];
}

/**
 * Returns the deduplicated ordered list of reachability endpoints advertised to
 * paired phones: BayaQUIC UDP (LAN & Tailscale), Tailscale HTTPS, LAN direct WS,
 * and any active VPN-free tunnel URL.
 */
export function discoverCandidateEndpoints(options: {
  tailnetEndpoint?: string | null;
  localPort: number;
  quicPort?: number;
  label?: HostLabel;
  bayaHome?: string;
}): string[] {
  const label = options.label ?? hostLabel();
  const candidates: string[] = [];
  const seen = new Set<string>();
  const add = (url: string | null | undefined) => {
    if (!url || seen.has(url)) return;
    seen.add(url);
    candidates.push(url);
  };
  if (options.quicPort && options.quicPort > 0) {
    for (const q of quicDirectEndpoints(options.quicPort)) {
      add(q);
    }
    add(publicQuicEndpoint());
  }
  add(readRelayUrl(options.bayaHome));
  if (options.tailnetEndpoint) add(options.tailnetEndpoint);
  for (const lan of lanDirectEndpoints(options.localPort, label)) {
    add(lan);
  }
  const tunnelBase = readTunnelUrl(options.bayaHome);
  if (tunnelBase) {
    add(normalizeDirectUrl(tunnelBase, label));
  }
  return candidates;
}

export interface TunnelHandle {
  url: string;
  directUrl: string;
  stop: () => void;
}

/**
 * Starts a zero-config VPN-free HTTPS tunnel via `cloudflared` (when installed)
 * pointing at the host's local pairing/direct port.
 */
export function startQuickTunnel(
  localPort: number,
  label: HostLabel = hostLabel(),
  timeoutMs = 20_000,
): Promise<TunnelHandle> {
  return new Promise((resolve, reject) => {
    let child: ChildProcess;
    try {
      child = spawn(
        "cloudflared",
        ["tunnel", "--no-autoupdate", "--url", `http://127.0.0.1:${localPort}`],
        { stdio: ["ignore", "pipe", "pipe"], windowsHide: true },
      );
    } catch (error) {
      reject(error);
      return;
    }

    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      child.kill();
      reject(new Error("Timed out waiting for cloudflared tunnel URL."));
    }, timeoutMs);

    const onChunk = (chunk: Buffer) => {
      if (settled) return;
      const text = chunk.toString("utf8");
      const match = /https:\/\/[a-z0-9-]+\.trycloudflare\.com/iu.exec(text);
      if (!match) return;
      settled = true;
      clearTimeout(timer);
      const url = match[0];
      const directUrl = `${url}/baya-pair/${label}/direct`;
      saveTunnelUrl(url);
      resolve({
        url,
        directUrl,
        stop: () => {
          saveTunnelUrl(null);
          child.kill();
        },
      });
    };

    child.stdout?.on("data", onChunk);
    child.stderr?.on("data", onChunk);
    child.once("error", (error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      reject(error);
    });
    child.once("exit", (code) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      reject(new Error(`cloudflared exited with code ${code ?? "unknown"}.`));
    });
  });
}
