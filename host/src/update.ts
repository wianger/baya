/**
 * `baya update`: replaces the single-file executable with the newest
 * `host-v<version>` release, after checking it against the release's
 * SHA256SUMS. A Baya run from source is updated with git instead.
 */
import { execFileSync } from "node:child_process";
import { createHash, verify } from "node:crypto";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { writeFileAtomicSync } from "./atomic_file.ts";
import { BAYA_HOME, ensureBayaHome } from "./config.ts";
import { UPDATE_PUBLIC_KEY_PEM } from "./update_key.ts";

const RELEASES_BASE = "https://api.github.com/repos/wianger/baya/releases?per_page=100";
const OWNED_DOWNLOAD_PREFIX = "https://github.com/wianger/baya/releases/download/";
const FETCH_TIMEOUT_MS = 30_000;
const MAX_RELEASE_PAGES = 5;

interface HostRelease {
  version: string;
  assets: Map<string, string>;
}

/** The executable's name in a release, for this or another platform. */
export function assetName(platform = process.platform, arch = process.arch): string {
  return `baya-${platform}-${arch}${platform === "win32" ? ".exe" : ""}`;
}

/** Negative, zero or positive, as for sorting: compares x.y.z versions. */
export function compareVersions(a: string, b: string): number {
  const pa = a.split(".").map(Number);
  const pb = b.split(".").map(Number);
  for (let i = 0; i < 3; i++) {
    const diff = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (diff !== 0) return diff;
  }
  return 0;
}

/** The newest published host release in a GitHub releases listing. */
export function newestRelease(listing: unknown): HostRelease | null {
  if (!Array.isArray(listing)) return null;
  let best: HostRelease | null = null;
  for (const release of listing) {
    if (release?.draft !== false) continue;
    const match = /^host-v(\d+\.\d+\.\d+)$/u.exec(String(release.tag_name ?? ""));
    if (!match) continue;
    const version = match[1]!;
    if (best && compareVersions(version, best.version) <= 0) continue;
    const assets = new Map<string, string>();
    for (const asset of Array.isArray(release.assets) ? release.assets : []) {
      if (typeof asset?.name === "string" && typeof asset?.browser_download_url === "string") {
        assets.set(asset.name, asset.browser_download_url);
      }
    }
    best = { version, assets };
  }
  return best;
}

/** The digest SHA256SUMS lists for [name], or null. */
export function expectedDigest(sums: string, name: string): string | null {
  for (const line of sums.split(/\r?\n/u)) {
    const [digest, file] = line.trim().split(/\s+\*?/u);
    if (file === name && digest && /^[0-9a-f]{64}$/u.test(digest)) return digest;
  }
  return null;
}

/** Verifies a detached base64 Ed25519 signature (`SHA256SUMS.sig`) over [sums]. */
export function verifySumsSignature(
  sums: Buffer,
  signatureBase64: string,
  publicKeyPem: string,
): boolean {
  try {
    const sig = Buffer.from(signatureBase64.trim(), "base64");
    if (sig.length !== 64) return false;
    return verify(null, sums, publicKeyPem, sig);
  } catch {
    return false;
  }
}

export interface InstallReleaseOptions {
  /** Optional Ed25519 public key (PEM) to verify `SHA256SUMS.sig`. */
  publicKeyPem?: string;
  /** When true, refuse an update if `SHA256SUMS.sig` is absent. */
  requireSignature?: boolean;
  /** Optional smoke check on the staged executable before swapping it live. */
  verifyBinary?: (stagedPath: string) => void;
}

function isOwnedDownloadUrl(url: string): boolean {
  try {
    const parsed = new URL(url);
    return (
      parsed.protocol === "https:" &&
      parsed.hostname === "github.com" &&
      !parsed.username &&
      !parsed.password &&
      parsed.href.startsWith(OWNED_DOWNLOAD_PREFIX)
    );
  } catch {
    return false;
  }
}

async function download(url: string): Promise<Buffer> {
  if (!isOwnedDownloadUrl(url)) {
    throw new Error(`Refusing download from unexpected release URL: ${url}`);
  }
  const response = await fetch(url, {
    headers: { "User-Agent": "baya-update" },
    signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
  });
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  return Buffer.from(await response.arrayBuffer());
}

export async function latestHostRelease(): Promise<HostRelease | null> {
  // App and host releases share one GitHub listing, so walk pages until a
  // host-v* tag is found (or the page budget ends).
  for (let page = 1; page <= MAX_RELEASE_PAGES; page++) {
    const response = await fetch(`${RELEASES_BASE}&page=${page}`, {
      headers: { Accept: "application/vnd.github+json", "User-Agent": "baya-update" },
      signal: AbortSignal.timeout(FETCH_TIMEOUT_MS),
    });
    if (!response.ok) throw new Error(`GitHub releases: HTTP ${response.status}`);
    const listing: unknown = await response.json();
    const found = newestRelease(listing);
    if (found) return found;
    if (!Array.isArray(listing) || listing.length < 100) break;
  }
  return null;
}

/** Where a release public key is pinned after the first signed update. */
const updateKeyPath = (bayaHome = BAYA_HOME): string => join(bayaHome, "update-key.pem");

/**
 * The key a release must be signed with: an explicit one, the environment's,
 * the one compiled in, or the one pinned by an earlier signed update.
 */
export function configuredUpdateKey(bayaHome = BAYA_HOME): string | null {
  const explicit = process.env["BAYA_UPDATE_PUBLIC_KEY"]?.trim();
  if (explicit) return explicit;
  const embedded = UPDATE_PUBLIC_KEY_PEM.trim();
  if (embedded) return embedded;
  try {
    const pinned = readFileSync(updateKeyPath(bayaHome), "utf8").trim();
    return pinned || null;
  } catch {
    return null;
  }
}

/** Remembers the key a signed release verified against, for the next update. */
export function pinUpdateKey(pem: string, bayaHome = BAYA_HOME): void {
  if (bayaHome === BAYA_HOME) ensureBayaHome();
  writeFileAtomicSync(updateKeyPath(bayaHome), pem.endsWith("\n") ? pem : `${pem}\n`, 0o600);
}

export interface InstalledRelease {
  /** True when SHA256SUMS.sig was verified against a release key. */
  signed: boolean;
}

/** Downloads [release]'s executable for this computer, checks and installs it. */
export async function installRelease(
  release: HostRelease,
  executable: string,
  options: InstallReleaseOptions = {},
): Promise<InstalledRelease> {
  const name = assetName();
  const url = release.assets.get(name);
  const sumsUrl = release.assets.get("SHA256SUMS");
  if (!url || !sumsUrl) throw new Error(`Release ${release.version} has no ${name}.`);

  const sigUrl = release.assets.get("SHA256SUMS.sig");
  const requireSignature =
    options.requireSignature ?? process.env["BAYA_REQUIRE_SIGNATURE"] === "1";
  let publicKey = options.publicKeyPem ?? configuredUpdateKey();
  if ((publicKey || requireSignature) && !sigUrl) {
    throw new Error(`Release ${release.version} is missing SHA256SUMS.sig; nothing was changed.`);
  }

  const [binary, sums, sig] = await Promise.all([
    download(url),
    download(sumsUrl),
    sigUrl ? download(sigUrl) : Promise.resolve<Buffer | null>(null),
  ]);

  // A release signed with no key configured yet: trust this release's
  // own published key once (first use), then pin it. Later releases must
  // verify against the pinned key even if the release page changes.
  let fetchedKey: string | null = null;
  if (sig && !publicKey) {
    const pubUrl = release.assets.get("SHA256SUMS.pub");
    if (pubUrl) {
      fetchedKey = (await download(pubUrl)).toString("utf8").trim();
      publicKey = fetchedKey;
    }
    if (!publicKey) {
      throw new Error(
        `Release ${release.version} is signed but no release key is configured; nothing was changed.`,
      );
    }
  }
  if (publicKey && !sig) {
    throw new Error(
      `Release ${release.version} has no SHA256SUMS.sig; refusing an unsigned update.`,
    );
  }
  if (requireSignature && !sig) {
    throw new Error(`Release ${release.version} is not signed; refusing an unsigned update.`);
  }
  if (publicKey && sig) {
    if (!verifySumsSignature(sums, sig.toString("utf8"), publicKey)) {
      throw new Error("SHA256SUMS signature check failed; nothing was changed.");
    }
  }

  const expected = expectedDigest(sums.toString("utf8"), name);
  const actual = createHash("sha256").update(binary).digest("hex");
  if (!expected || expected !== actual) {
    throw new Error(`${name} does not match its checksum; nothing was changed.`);
  }

  // Stage and validate the new executable before touching the live binary or pinning TOFU key.
  const staged = `${executable}.new`;
  const backup = `${executable}.old`;
  writeFileSync(staged, binary);
  if (process.platform !== "win32") chmodSync(staged, 0o755);
  try {
    options.verifyBinary?.(staged);
  } catch (error) {
    rmSync(staged, { force: true });
    throw error;
  }

  if (fetchedKey) {
    try {
      pinUpdateKey(fetchedKey);
    } catch {
      // The release is verified; failing to remember the key only means
      // the next signed release is trusted on first use again.
    }
  }

  if (process.platform === "win32") {
    // A running .exe cannot be overwritten, but it can be moved aside.
    rmSync(backup, { force: true });
    renameSync(executable, backup);
    try {
      renameSync(staged, executable);
    } catch (error) {
      rmSync(staged, { force: true });
      try {
        renameSync(backup, executable);
      } catch {
        // Nothing else to recover.
      }
      throw error;
    }
  } else {
    if (existsSync(executable)) {
      try {
        copyFileSync(executable, backup);
      } catch {
        // Best-effort backup; atomic rename still protects the live binary.
      }
    }
    try {
      renameSync(staged, executable);
    } catch (error) {
      rmSync(staged, { force: true });
      throw error;
    }
  }
  return { signed: Boolean(publicKey && sig) };
}

/** Removes the copy a Windows update moved aside, once it is no longer running. */
export function cleanUpAfterUpdate(executable: string): void {
  const old = `${executable}.old`;
  if (existsSync(old)) rmSync(old, { force: true });
}

export interface PendingUpdateRecord {
  fromVersion: string;
  toVersion: string;
  executable: string;
  backup: string;
  startedAt: string;
}

const pendingUpdatePath = (bayaHome = BAYA_HOME) => join(bayaHome, "pending-update.json");

/** Smoke-checks a staged binary by running `--version` and checking [expectedVersion]. */
export function smokeVerifyBinary(stagedPath: string, expectedVersion: string): void {
  const out = execFileSync(stagedPath, ["--version"], {
    timeout: 5_000,
    encoding: "utf8",
    windowsHide: true,
  }).trim();
  if (!out.includes(expectedVersion)) {
    throw new Error(
      `Staged binary reported version "${out}" instead of "${expectedVersion}"; aborting update.`,
    );
  }
}

export function writePendingUpdate(record: PendingUpdateRecord, bayaHome = BAYA_HOME): void {
  if (bayaHome === BAYA_HOME) ensureBayaHome();
  writeFileAtomicSync(pendingUpdatePath(bayaHome), `${JSON.stringify(record, null, 2)}\n`, 0o600);
}

export function readPendingUpdate(bayaHome = BAYA_HOME): PendingUpdateRecord | null {
  try {
    const file = pendingUpdatePath(bayaHome);
    if (!existsSync(file)) return null;
    const raw = JSON.parse(readFileSync(file, "utf8")) as Partial<PendingUpdateRecord>;
    if (
      typeof raw.fromVersion === "string" &&
      typeof raw.toVersion === "string" &&
      typeof raw.executable === "string" &&
      typeof raw.backup === "string"
    ) {
      return {
        fromVersion: raw.fromVersion,
        toVersion: raw.toVersion,
        executable: raw.executable,
        backup: raw.backup,
        startedAt: typeof raw.startedAt === "string" ? raw.startedAt : "",
      };
    }
    return null;
  } catch {
    return null;
  }
}

export function clearPendingUpdate(bayaHome = BAYA_HOME): void {
  rmSync(pendingUpdatePath(bayaHome), { force: true });
}

/**
 * Restores `${executable}.old` back over [executable] if a newly installed
 * release fails post-restart health verification.
 */
export function rollbackRelease(executable: string, bayaHome = BAYA_HOME): boolean {
  const backup = `${executable}.old`;
  if (!existsSync(backup)) {
    clearPendingUpdate(bayaHome);
    return false;
  }
  const failed = `${executable}.failed`;
  rmSync(failed, { force: true });
  try {
    if (existsSync(executable)) {
      renameSync(executable, failed);
    }
    renameSync(backup, executable);
    if (process.platform !== "win32") chmodSync(executable, 0o755);
    rmSync(failed, { force: true });
    clearPendingUpdate(bayaHome);
    return true;
  } catch (error) {
    // Try to put the current binary back if restore itself failed.
    if (!existsSync(executable) && existsSync(failed)) {
      try {
        renameSync(failed, executable);
      } catch {
        // Best-effort recovery.
      }
    }
    throw error;
  }
}

/**
 * Polls [probe] for up to [timeoutMs] after an update restart. Returns `true`
 * as soon as [probe] succeeds, or `false` if the updated host never became healthy.
 */
export async function verifyRunningHealth(
  probe: () => Promise<boolean>,
  options: { timeoutMs?: number; intervalMs?: number } = {},
): Promise<boolean> {
  const timeoutMs = options.timeoutMs ?? 10_000;
  const intervalMs = options.intervalMs ?? 500;
  const deadline = Date.now() + timeoutMs;
  while (Date.now() <= deadline) {
    try {
      if (await probe()) return true;
    } catch {
      // Keep polling until deadline.
    }
    if (Date.now() >= deadline) break;
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
  return false;
}
