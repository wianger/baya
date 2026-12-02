import { chmodSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME } from "../config.ts";

export interface AgentHookInstallResult {
  hooksDir: string;
  bridgePath: string;
  piExtensionPath: string;
  envPath: string;
  piAutoInstalled: boolean;
  changed: boolean;
}

const BRIDGE_SCRIPT = `#!/usr/bin/env node
// Baya universal agent hook bridge (dsh / agy / pi / codex / custom ACP agents).
// Reads a JSON hook payload from stdin (or CLI flags) and forwards it to the
// running Baya Host's localhost /hooks/<agent> endpoint with Bearer auth.
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

function parseArgs(argv) {
  const out = { agent: process.env.BAYA_AGENT || "generic", event: "", cwd: "", sessionId: "", tool: "" };
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    const v = argv[i + 1];
    if (k === "--agent" && v) { out.agent = v; i++; }
    else if (k === "--event" && v) { out.event = v; i++; }
    else if (k === "--cwd" && v) { out.cwd = v; i++; }
    else if (k === "--session-id" && v) { out.sessionId = v; i++; }
    else if (k === "--tool" && v) { out.tool = v; i++; }
  }
  return out;
}

function loadHookTarget(bayaHome) {
  const envUrl = process.env.BAYA_HOOK_BASE_URL;
  const envToken = process.env.BAYA_HOOK_TOKEN;
  if (envUrl && envToken) return { baseUrl: envUrl.replace(/\\/+$/u, ""), token: envToken };
  const cfgPath = join(bayaHome, "runtime", "hook.json");
  if (!existsSync(cfgPath)) return null;
  try {
    const parsed = JSON.parse(readFileSync(cfgPath, "utf8"));
    if (typeof parsed.port === "number" && typeof parsed.token === "string") {
      return { baseUrl: \`http://127.0.0.1:\${parsed.port}\`, token: parsed.token };
    }
  } catch {}
  return null;
}

async function readStdin() {
  if (process.stdin.isTTY) return "";
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  return Buffer.concat(chunks).toString("utf8").trim();
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const bayaHome = process.env.BAYA_HOME || join(homedir(), ".baya");
  const target = loadHookTarget(bayaHome);
  if (!target) return;

  const raw = await readStdin();
  let payload = {};
  if (raw) {
    try {
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed === "object") payload = parsed;
    } catch {
      payload = { text: raw };
    }
  }
  if (args.event && !payload.event) {
    payload.event = args.event;
  }
  if (!payload.event && typeof payload.hook_event_name === "string") {
    payload.event = payload.hook_event_name;
  }
  if (args.cwd && !payload.cwd) payload.cwd = args.cwd;
  if (!payload.cwd) payload.cwd = process.cwd();
  if (args.sessionId && !payload.session_id) payload.session_id = args.sessionId;
  if (args.tool && !payload.tool_name) payload.tool_name = args.tool;

  const safeAgent = String(args.agent || "generic").replace(/[^a-z0-9_-]/giu, "") || "generic";
  const res = await fetch(\`\${target.baseUrl}/hooks/\${safeAgent}\`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Authorization: \`Bearer \${target.token}\`,
    },
    body: JSON.stringify(payload),
    signal: AbortSignal.timeout(130_000),
  }).catch(() => null);
  if (!res || !res.ok) return;
  const text = await res.text();
  if (text.trim()) process.stdout.write(\`\${text.trim()}\\n\`);
}

main().catch(() => {});
`;

const PI_EXTENSION_SCRIPT = `// Baya live hook extension for the Pi coding agent (\`pi --extension ...\`).
// Forwards structured lifecycle and approval events directly to Baya Host's
// localhost /hooks/pi endpoint with zero subprocess overhead.
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

function loadHookTarget() {
  const bayaHome = process.env.BAYA_HOME || join(homedir(), ".baya");
  const cfgPath = join(bayaHome, "runtime", "hook.json");
  if (!existsSync(cfgPath)) return null;
  try {
    const parsed = JSON.parse(readFileSync(cfgPath, "utf8"));
    if (typeof parsed.port === "number" && typeof parsed.token === "string") {
      return { url: \`http://127.0.0.1:\${parsed.port}/hooks/pi\`, token: parsed.token };
    }
  } catch {}
  return null;
}

async function emitBayaHook(eventName, detail = {}) {
  const target = loadHookTarget();
  if (!target) return null;
  const payload = {
    event: eventName,
    cwd: detail.cwd || process.cwd(),
    ...(detail.sessionId ? { session_id: detail.sessionId } : {}),
    ...(detail.toolName ? { tool_name: detail.toolName } : {}),
    ...(detail.toolInput ? { tool_input: detail.toolInput } : {}),
    ...(detail.recordFile ? { transcript_path: detail.recordFile } : {}),
  };
  try {
    const res = await fetch(target.url, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: \`Bearer \${target.token}\`,
      },
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(eventName === "PermissionRequest" ? 130_000 : 3_000),
    });
    if (!res.ok) return null;
    const body = await res.text();
    return body.trim() ? JSON.parse(body) : null;
  } catch {
    return null;
  }
}

export default function bayaPiExtension(pi) {
  if (!pi || typeof pi.on !== "function") return;
  const bind = (src, dst) => {
    pi.on(src, async (ev) => {
      await emitBayaHook(dst, {
        cwd: ev?.cwd || process.cwd(),
        sessionId: ev?.sessionId || ev?.session_id,
        toolName: ev?.toolName || ev?.tool?.name,
        toolInput: ev?.input || ev?.args,
      });
    });
  };
  bind("turn_start", "turn_start");
  bind("turn_end", "turn_end");
  bind("tool_call", "tool_call");
  bind("tool_result", "tool_call");
}
`;

function writeIfChanged(path: string, content: string, mode: number): boolean {
  if (existsSync(path)) {
    try {
      if (readFileSync(path, "utf8") === content) return false;
    } catch {
      // Rewrite below.
    }
  }
  writeFileAtomicSync(path, content, mode);
  try {
    chmodSync(path, mode);
  } catch {
    // Windows ignores POSIX chmod bits cleanly.
  }
  return true;
}

/**
 * Installs idempotent cross-agent hook bridge scripts and Pi extension under
 * `~/.baya/hooks/` so `dsh`, `agy`, `pi`, and custom agents can push live
 * structured events & approvals to `POST /hooks/:agent`.
 */
export function installAgentHooks(
  target: { port: number; token: string },
  options?: { bayaHome?: string; homeDir?: string },
): AgentHookInstallResult {
  const bayaHome = options?.bayaHome ?? BAYA_HOME;
  const userHome = options?.homeDir ?? homedir();
  const hooksDir = join(bayaHome, "hooks");
  mkdirSync(hooksDir, { recursive: true, mode: 0o700 });

  const bridgePath = join(hooksDir, "baya-hook-bridge.mjs");
  const piExtensionPath = join(hooksDir, "pi-baya-extension.mjs");
  const envPath = join(hooksDir, "env.sh");

  const envContent = [
    "# Generated by Baya Host for non-Claude agent hooks (dsh / agy / pi / custom)",
    `export BAYA_HOOK_BASE_URL="http://127.0.0.1:${target.port}"`,
    `export BAYA_HOOK_TOKEN="${target.token}"`,
    `export BAYA_HOOK_BRIDGE="${bridgePath}"`,
    `export BAYA_PI_EXTENSION="${piExtensionPath}"`,
    "",
  ].join("\n");

  let changed = false;
  if (writeIfChanged(bridgePath, BRIDGE_SCRIPT, 0o755)) changed = true;
  if (writeIfChanged(piExtensionPath, PI_EXTENSION_SCRIPT, 0o644)) changed = true;
  if (writeIfChanged(envPath, envContent, 0o600)) changed = true;

  // Auto-install Pi extension shim only when Pi's config directory already exists.
  let piAutoInstalled = false;
  const piAgentDir = join(userHome, ".pi", "agent");
  if (existsSync(piAgentDir)) {
    const piExtDir = join(piAgentDir, "extensions");
    mkdirSync(piExtDir, { recursive: true });
    const shimPath = join(piExtDir, "baya-bridge.mjs");
    if (writeIfChanged(shimPath, PI_EXTENSION_SCRIPT, 0o644)) changed = true;
    piAutoInstalled = true;
  }

  return {
    hooksDir,
    bridgePath,
    piExtensionPath,
    envPath,
    piAutoInstalled,
    changed,
  };
}
