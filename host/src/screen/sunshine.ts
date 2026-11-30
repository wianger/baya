/**
 * Sunshine on this computer, run for the phone: the host that streams the
 * screen to Baya's Moonlight core (the GameStream protocol: hardware
 * encoding, RTP with FEC over UDP, tens of milliseconds end to end).
 *
 * Baya owns Sunshine's web account: it sets one on a fresh install and
 * keeps it in ~/.baya/sunshine.json, then completes a phone's pairing by
 * handing Sunshine the PIN the phone made up, so nobody types one.
 */

import { randomBytes } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { request } from "node:https";
import { join } from "node:path";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME, ensureBayaHome } from "../config.ts";

const API = { host: "127.0.0.1", port: 47990 };
const EXECUTABLE = "C:\\Program Files\\Sunshine\\sunshine.exe";

interface Account {
  username: string;
  password: string;
}

export type SunshineState =
  | { ready: true }
  | { ready: false; reason: "not_windows" | "not_installed" | "not_running" | "foreign_account" };

export interface SunshineOptions {
  host?: string;
  port?: number;
  platform?: NodeJS.Platform;
  executableExists?: () => boolean;
  bayaHome?: string;
  pollIntervalMs?: number;
}

const accountPath = (bayaHome = BAYA_HOME) => join(bayaHome, "sunshine.json");

function readAccount(bayaHome = BAYA_HOME): Account | null {
  try {
    const value = JSON.parse(readFileSync(accountPath(bayaHome), "utf8")) as Partial<Account>;
    return typeof value.username === "string" && typeof value.password === "string"
      ? { username: value.username, password: value.password }
      : null;
  } catch {
    return null;
  }
}

/** Sunshine's web API on this computer; its certificate is its own, self-signed. */
function api(
  method: "GET" | "POST",
  path: string,
  options: { account?: Account | null; body?: unknown; host?: string; port?: number } = {},
): Promise<{ status: number; json: Record<string, unknown> | null }> {
  return new Promise((resolve, reject) => {
    const body = options.body === undefined ? undefined : JSON.stringify(options.body);
    const account = options.account;
    const req = request(
      {
        host: options.host ?? API.host,
        port: options.port ?? API.port,
        method,
        path,
        rejectUnauthorized: false,
        timeout: 5000,
        headers: {
          ...(body
            ? { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) }
            : {}),
          ...(account
            ? {
                Authorization: `Basic ${Buffer.from(`${account.username}:${account.password}`).toString("base64")}`,
              }
            : {}),
        },
      },
      (res) => {
        let text = "";
        res.setEncoding("utf8");
        res.on("data", (chunk: string) => {
          text += chunk;
        });
        res.on("end", () => {
          let json: Record<string, unknown> | null = null;
          try {
            json = JSON.parse(text) as Record<string, unknown>;
          } catch {
            json = null;
          }
          resolve({ status: res.statusCode ?? 0, json });
        });
      },
    );
    req.on("timeout", () => req.destroy(new Error("Sunshine did not answer.")));
    req.on("error", reject);
    if (body) req.write(body);
    req.end();
  });
}

/**
 * Whether Sunshine can stream this screen now, setting Baya's account on
 * a fresh install.
 */
export async function sunshineState(opts: SunshineOptions = {}): Promise<SunshineState> {
  const platform = opts.platform ?? process.platform;
  if (platform !== "win32") return { ready: false, reason: "not_windows" };
  const exists = opts.executableExists ?? (() => existsSync(EXECUTABLE));
  if (!exists()) return { ready: false, reason: "not_installed" };
  const home = opts.bayaHome ?? BAYA_HOME;
  let account = readAccount(home);
  let probe: Awaited<ReturnType<typeof api>>;
  try {
    probe = await api("GET", "/api/pin", {
      account,
      ...(opts.host ? { host: opts.host } : {}),
      ...(opts.port ? { port: opts.port } : {}),
    });
  } catch {
    return { ready: false, reason: "not_running" };
  }
  if (probe.status === 200) return { ready: true };
  // A fresh install sends everything to /welcome until an account exists.
  if (probe.status === 307 || probe.status === 302) {
    const created = { username: "baya", password: randomBytes(18).toString("base64url") };
    const set = await api("POST", "/api/password", {
      ...(opts.host ? { host: opts.host } : {}),
      ...(opts.port ? { port: opts.port } : {}),
      body: {
        newUsername: created.username,
        newPassword: created.password,
        confirmNewPassword: created.password,
      },
    });
    if (set.status === 200 && set.json?.["status"] === true) {
      if (!opts.bayaHome) ensureBayaHome();
      writeFileAtomicSync(accountPath(home), `${JSON.stringify(created, null, 2)}\n`, 0o600);
      account = created;
      return (
        await api("GET", "/api/pin", {
          account,
          ...(opts.host ? { host: opts.host } : {}),
          ...(opts.port ? { port: opts.port } : {}),
        })
      ).status === 200
        ? { ready: true }
        : { ready: false, reason: "foreign_account" };
    }
  }
  // Someone set Sunshine up by hand: `baya remote login` takes that account.
  return { ready: false, reason: "foreign_account" };
}

/** Keeps an account someone set in Sunshine's web UI, after checking it. */
export async function sunshineLogin(
  username: string,
  password: string,
  opts: SunshineOptions = {},
): Promise<boolean> {
  const account = { username, password };
  const res = await api("GET", "/api/pin", {
    account,
    ...(opts.host ? { host: opts.host } : {}),
    ...(opts.port ? { port: opts.port } : {}),
  });
  if (res.status !== 200) return false;
  const home = opts.bayaHome ?? BAYA_HOME;
  if (!opts.bayaHome) ensureBayaHome();
  writeFileAtomicSync(accountPath(home), `${JSON.stringify(account, null, 2)}\n`, 0o600);
  return true;
}

/**
 * Completes a phone's pairing with [pin]: the phone asked Sunshine to pair
 * a moment ago, and its request waits in Sunshine's list until then.
 */
export async function sunshinePin(
  pin: string,
  name: string,
  timeoutMs = 20_000,
  opts: SunshineOptions = {},
): Promise<void> {
  if (!/^\d{4}$/u.test(pin)) throw new Error("A pairing PIN is four digits.");
  const home = opts.bayaHome ?? BAYA_HOME;
  const account = readAccount(home);
  if (!account) throw new Error("Baya has no Sunshine account here yet.");
  const pollMs = opts.pollIntervalMs ?? 400;
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    const pending = await api("GET", "/api/pin", {
      account,
      ...(opts.host ? { host: opts.host } : {}),
      ...(opts.port ? { port: opts.port } : {}),
    });
    const pairings = Array.isArray(pending.json?.["pairings"])
      ? (pending.json["pairings"] as Array<Record<string, unknown>>)
      : [];
    const newest = pairings.at(-1);
    const id = newest?.["pairing_id"] ?? newest?.["id"];
    if (typeof id === "string") {
      const done = await api("POST", "/api/pin", {
        account,
        ...(opts.host ? { host: opts.host } : {}),
        ...(opts.port ? { port: opts.port } : {}),
        body: { pairing_id: id, pin, name: name.slice(0, 64) || "Baya" },
      });
      if (done.status === 200 && done.json?.["status"] !== false) return;
      throw new Error(`Sunshine refused the PIN (${String(done.json?.["error"] ?? done.status)}).`);
    }
    await new Promise((resolve) => setTimeout(resolve, pollMs));
  }
  throw new Error("The phone's pairing request did not reach Sunshine.");
}

/**
 * Installs Sunshine with winget, for a phone that asked to control this
 * screen: Windows asks the person at the computer to allow it once.
 */
export async function installSunshine(): Promise<SunshineState> {
  if (process.platform !== "win32") return { ready: false, reason: "not_windows" };
  const { spawn } = await import("node:child_process");
  const code = await new Promise<number | null>((resolve) => {
    const child = spawn(
      "winget",
      [
        "install",
        "--source",
        "winget",
        "--id",
        "LizardByte.Sunshine",
        "--silent",
        "--disable-interactivity",
        "--accept-package-agreements",
        "--accept-source-agreements",
      ],
      { stdio: "ignore", windowsHide: true },
    );
    child.once("error", () => resolve(null));
    child.once("exit", resolve);
  });
  // Already there counts too: winget says so with a code of its own.
  if (code !== 0 && !existsSync(EXECUTABLE)) {
    throw new Error("winget could not install Sunshine on the computer.");
  }
  // Its service takes a moment to answer after the install.
  for (let tries = 0; tries < 20; tries++) {
    const state = await sunshineState();
    if (state.ready || state.reason !== "not_running") return state;
    await new Promise((resolve) => setTimeout(resolve, 1500));
  }
  return sunshineState();
}
