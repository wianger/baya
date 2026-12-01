#!/usr/bin/env node
import { spawn } from "node:child_process";
import {
  closeSync,
  createReadStream,
  existsSync,
  fstatSync,
  mkdirSync,
  openSync,
  renameSync,
  statSync,
  watch,
  writeSync,
} from "node:fs";
import { hostname } from "node:os";
import { join, resolve } from "node:path";
import { SessionHub } from "./acp/hub.ts";
import { booleanFlag, type ParsedArgs, parseArgs, stringFlag } from "./cli/args.ts";
import { agentsCommand, doctorCommand, remoteCommand } from "./cli/diagnostics.ts";
import {
  devicesCommand,
  LABEL_NAMES,
  type PairInvite,
  pairCommand,
  pairingUriFromWindow,
  printPairingCode,
  unpairCommand,
} from "./cli/pairing.ts";
import {
  bold,
  cyan,
  dim,
  duration,
  green,
  hint,
  ok,
  out,
  red,
  suggest,
  table,
  warn,
} from "./cli/ui.ts";
import { BAYA_HOME, defaultAgentId, ensureBayaHome, loadConfig } from "./config.ts";
import { controlCall, readControlInfo } from "./control/client.ts";
import { HookHttpServer } from "./control/hook_server.ts";
import type { HostStatus, SessionStatus } from "./control/protocol.ts";
import { ControlServer } from "./control/server.ts";
import { herdr } from "./herdr/core.ts";
import { hookOutput, hookQuestion, installClaudeHooks } from "./integrations/claude_hooks.ts";
import { getOrCreateEd25519Keypair, listPeers } from "./pairing/storage.ts";
import { issuePendingPairToken } from "./pairing/token_store.ts";
import { packaged, selfCommand } from "./runtime/self.ts";
import { hostMetrics } from "./runtime/system_metrics.ts";
import { stopProbes } from "./runtime/usage_probes.ts";
import { packageVersion } from "./runtime/version.ts";
import { installStartup, uninstallStartup } from "./service.ts";
import { folderName } from "./session/registry.ts";
import {
  directEndpoint,
  hostLabel,
  serveCommand,
  TailnetPairingServer,
  tailnetPairPort,
  tailnetSelf,
} from "./tailnet/pairing_server.ts";
import { DirectServer, transportStats } from "./transport/direct_server.ts";
import { QuicDirectServer } from "./transport/quic_server.ts";
import {
  discoverCandidateEndpoints,
  readTunnelUrl,
  saveTunnelUrl,
  startQuickTunnel,
} from "./transport/tunnel.ts";
import { UdpRelayServer } from "./transport/udp_relay.ts";
import {
  cleanUpAfterUpdate,
  clearPendingUpdate,
  compareVersions,
  installRelease,
  latestHostRelease,
  rollbackRelease,
  smokeVerifyBinary,
  verifyRunningHealth,
  writePendingUpdate,
} from "./update.ts";
import { resolveDirectory } from "./workspace/directories.ts";

const LOG_FILE = join(BAYA_HOME, "logs", "host.log");

const HELP =
  () => `${bold("baya")} ${dim(packageVersion())} — drive your coding agents from your phone

${bold("Get started")}
  baya                    Start Baya in the background; shows a pairing code if no phone is paired
  baya pair               Show a code to pair another phone

${bold("Sessions")}
  baya status             Host, phones and sessions at a glance
  baya open [folder]      Add a session in a folder  ${dim("--agent <id>")}
  baya close <session>    Remove a session and its history  ${dim("(id prefix or title)")}

${bold("Agents")} ${dim("— any command that speaks ACP (agentclientprotocol.com)")}
  baya agents             List agents
  baya agents add <id> [--name <name>] -- [NAME=value…] <command> [args…]
  baya agents remove <id>
  baya agents default <id>

${bold("Remote control")} ${dim("— Windows: Sunshine streams this screen to the phone")}
  baya remote             Whether the phone can control this screen
  baya remote install     Install Sunshine  ${dim("(Windows asks for admin rights once)")}
  baya remote login <user> <password>  Use a Sunshine account set up by hand

${bold("Phones")}
  baya devices            List paired phones
  baya unpair <phone>     Revoke a phone  ${dim("(name or key prefix)")}

${bold("Host")}
  baya start | stop | restart
  baya tunnel [set <url>|clear]   Expose host without VPN (Cloudflare Quick Tunnel or custom HTTPS)
  baya relay [--port 7482]        Run a zero-trust stateless UDP relay for Symmetric NAT fallback
  baya logs [-f]          Show the host log  ${dim("-f follows it")}
  baya doctor             Check Tailscale, identity, agents and pairing
  baya autostart on|off   Start Baya when you log in  ${dim("(no admin rights)")}
  baya update [--check]   Update to the newest release  ${dim("(the single-file baya)")}

${dim("Add --json to status, devices, agents, pair or doctor for machine-readable output.")}
`;

const COMMANDS = [
  "up",
  "serve",
  "start",
  "stop",
  "restart",
  "status",
  "open",
  "close",
  "pair",
  "devices",
  "unpair",
  "logs",
  "doctor",
  "agents",
  "remote",
  "tunnel",
  "relay",
  "autostart",
  "update",
  "help",
  "version",
] as const;

// ── helpers ─────────────────────────────────────────────────────────────────

function json(args: ParsedArgs): boolean {
  return booleanFlag(args, "json");
}

function printJson(value: unknown): void {
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`);
}

function agentFlag(args: ParsedArgs): string | undefined {
  const value = stringFlag(args, "agent");
  if (value === undefined) return undefined;
  if (!loadConfig().agents.some((agent) => agent.id === value)) {
    throw new Error(`No agent named "${value}". See \`baya agents\`.`);
  }
  return value;
}

async function hostStatus(timeoutMs = 1_500): Promise<HostStatus | null> {
  if (!readControlInfo()) return null;
  try {
    return await controlCall<HostStatus>("status", undefined, timeoutMs);
  } catch {
    return null;
  }
}

function sessionRows(sessions: SessionStatus[]): string[] {
  return table(
    sessions.map((session) => [
      session.error
        ? red("× failed")
        : session.working
          ? cyan("● working")
          : session.running
            ? green("● ready")
            : dim("○ idle"),
      bold(session.title),
      session.agent,
      dim(session.id.slice(0, 8)),
      dim(session.error ?? session.cwd),
    ]),
  ).map((line) => `  ${line}`);
}

async function printStatus(status: HostStatus): Promise<void> {
  const peers = await listPeers();
  out(
    ok(`Host running ${dim(`pid ${status.pid} · up ${duration(Date.now() - status.started_at)}`)}`),
    status.direct
      ? ok(`Phones reach it at ${dim(status.direct)}`)
      : warn("Phones can't reach this host yet"),
    peers.length > 0
      ? ok(
          `${peers.length} phone${peers.length === 1 ? "" : "s"} paired${dim(
            ` · ${status.phones_connected} connected`,
          )}`,
        )
      : warn("No phone paired"),
  );
  if (!status.direct) out(hint("baya doctor"));
  else if (peers.length === 0) out(hint("baya pair"));
  if (loadConfig().agents.length === 0) {
    out(warn("No agent set up"), hint("baya agents add <id> -- <command that speaks ACP>"));
  }
  out("", bold("Sessions"));
  if (status.sessions.length === 0)
    out(dim("  none — start one from the app, or: baya open <folder>"));
  else out(...sessionRows(status.sessions));
}

// ── host lifecycle ──────────────────────────────────────────────────────────

async function startBackground(): Promise<HostStatus> {
  const current = await hostStatus();
  if (current) return current;

  ensureBayaHome();
  mkdirSync(join(BAYA_HOME, "runtime"), { recursive: true, mode: 0o700 });
  mkdirSync(join(BAYA_HOME, "logs"), { recursive: true, mode: 0o700 });
  const [executable, ...prefix] = selfCommand();
  const serveArgs = [...prefix, "serve", "--log", LOG_FILE];
  if (process.platform === "win32") {
    // Start-Process gives the host a console of its own with its window
    // hidden. Agents and every tool they run share it; a host without a
    // console would make each of those open a visible console window.
    const quote = (value: string): string => `'${value.replace(/'/g, "''")}'`;
    const argumentList = serveArgs.map((arg) => `"${arg}"`).join(" ");
    const script = `Start-Process -WindowStyle Hidden -FilePath ${quote(executable!)} -ArgumentList ${quote(argumentList)}`;
    await new Promise<void>((done, fail) => {
      spawn(
        "powershell.exe",
        [
          "-NoProfile",
          "-NonInteractive",
          "-EncodedCommand",
          Buffer.from(script, "utf16le").toString("base64"),
        ],
        { env: { ...process.env }, stdio: "ignore", windowsHide: true },
      )
        .on("error", fail)
        .on("exit", () => done());
    });
  } else {
    spawn(executable!, serveArgs, {
      detached: true,
      env: { ...process.env },
      stdio: "ignore",
    }).unref();
  }
  for (let attempt = 0; attempt < 75; attempt++) {
    await new Promise((done) => setTimeout(done, 200));
    const status = await hostStatus();
    if (status) return status;
  }
  throw new Error("Baya did not start. See the log: baya logs");
}

/**
 * Stops the running host and waits for its process to be gone, not just its
 * control socket: until then it still holds the phones' port, and a host
 * started meanwhile finds it taken (phones then can't reach it). A busy
 * host that answers status slowly is still stopped.
 */
async function stopHost(): Promise<boolean> {
  const info = readControlInfo();
  const alive = (pid: number) => {
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  };
  if (!info || !alive(info.pid)) return false;
  // Asked to stop: the process behind that pid is Baya's (a stale file's
  // pid may be another program's now, left alone).
  const asked = await controlCall("stop", undefined, 3_000).then(
    () => true,
    () => false,
  );
  if (!asked) {
    // Control HTTP timed out or failed: fall back to SIGTERM directly.
    try {
      process.kill(info.pid, "SIGTERM");
    } catch {
      return false;
    }
  }
  for (let attempt = 0; attempt < 50; attempt++) {
    if (!alive(info.pid)) return true;
    await new Promise((done) => setTimeout(done, 100));
  }
  try {
    process.kill(info.pid, "SIGKILL");
  } catch {
    // Already exited.
  }
  for (let attempt = 0; attempt < 60; attempt++) {
    if (!alive(info.pid)) return true;
    await new Promise((done) => setTimeout(done, 50));
  }
  // Still there: a second host beside it would find its ports taken.
  throw new Error(`Baya host ${info.pid} did not stop; stop it and try again.`);
}

/** `baya`: the one command a new user needs. */
async function up(args: ParsedArgs): Promise<void> {
  const already = await hostStatus();
  const status = already ?? (await startBackground());
  if (json(args)) return printJson(status);
  if (!already) out(ok("Baya started"), "");
  await printStatus(status);
  if (status.direct && (await listPeers()).length === 0) {
    out(
      "",
      bold("Pair your phone"),
      `In the Baya app, choose "Use Tailscale" and type ${bold(status.tailnet ?? "")}, or scan:`,
    );
    await printPairingCode(await controlCall<PairInvite>("pair"));
  }
}

const MAX_LOG_BYTES = 10 * 1024 * 1024;

/** Sends the host's output to [path], rotating once it exceeds 10 MiB. */
function logTo(path: string): void {
  let fd = openSync(path, "a", 0o600);
  let writes = 0;
  const maybeRotate = () => {
    if (++writes < 256) return;
    writes = 0;
    try {
      if (fstatSync(fd).size < MAX_LOG_BYTES) return;
      closeSync(fd);
      renameSync(path, `${path}.1`);
      fd = openSync(path, "a", 0o600);
    } catch {
      // Keep writing to the open handle if rotation fails.
    }
  };
  const write = (chunk: string | Uint8Array): boolean => {
    maybeRotate();
    if (typeof chunk === "string") writeSync(fd, chunk);
    else writeSync(fd, chunk);
    return true;
  };
  process.stdout.write = write as typeof process.stdout.write;
  process.stderr.write = write as typeof process.stderr.write;
}

/**
 * `baya hook claude`: Claude Code's hook. Reads its event, asks this
 * computer's Baya, and prints the phone's answer as Claude Code takes it;
 * prints nothing (its TUI asks) on anything else, and always exits 0.
 */
async function hook(args: ParsedArgs): Promise<void> {
  try {
    if (args.positionals[0] !== "claude") return;
    const chunks: Buffer[] = [];
    for await (const chunk of process.stdin) chunks.push(chunk as Buffer);
    const input = JSON.parse(Buffer.concat(chunks).toString("utf8")) as Record<string, unknown>;
    const question = hookQuestion(input);
    if (!question) return;
    const { answer } = await controlCall<{ answer: Record<string, unknown> | null }>(
      "ask",
      question,
      145_000,
    );
    const output = hookOutput(input, answer);
    if (output) process.stdout.write(`${JSON.stringify(output)}\n`);
  } catch {
    // Baya not running, or no answer: Claude Code asks in its TUI.
  }
}

async function runForeground(): Promise<void> {
  if (await hostStatus()) throw new Error("Baya is already running. See `baya status`.");
  const hub = new SessionHub({ panes: true });
  let control: ControlServer | null = null;
  let hookServer: HookHttpServer | null = null;
  let quicServer: QuicDirectServer | null = null;
  let stopTailnet: (() => void) | null = null;
  let stopping = false;
  const shutdown = async (): Promise<void> => {
    if (stopping) return;
    stopping = true;
    // Guarantee the process exits and releases port :7480/:7481 even if keep-alive
    // HTTP sockets linger.
    const deadline = setTimeout(() => process.exit(0), 1_500);
    deadline.unref();
    stopTailnet?.();
    quicServer?.close();
    hub.stop();
    await Promise.race([
      Promise.allSettled([stopProbes(herdr), hookServer?.close(), control?.close()]),
      new Promise((resolve) => setTimeout(resolve, 600)),
    ]);
    herdr.dispose();
    process.exit(0);
  };
  process.on("SIGINT", () => void shutdown());
  process.on("SIGTERM", () => void shutdown());

  await hub.start();
  hostMetrics.ensureStarted(() => transportStats().lastRttMs);
  control = new ControlServer(hub, () => void shutdown());
  // Start the loopback HTTP hook endpoint before installing Claude hooks so
  // approvals arrive directly over localhost without spawning a child process.
  hookServer = new HookHttpServer(hub);
  const hookEndpoint = await hookServer.start();
  try {
    const hookTarget =
      process.env["BAYA_HOOK_MODE"] === "command"
        ? undefined
        : { url: hookEndpoint.url, token: hookEndpoint.token };
    if (installClaudeHooks(undefined, hookTarget)) {
      process.stdout.write("[baya] Claude Code hooks installed: its questions reach the phone.\n");
    }
  } catch {
    // Its settings unwritable: its TUI asks, as before.
  }
  // Start multi-stream BayaQUIC UDP transport alongside WS (best-effort so a
  // busy UDP port never blocks the TCP/WS listener).
  const quicPort = tailnetPairPort() + 1;
  const quic = new QuicDirectServer(hub);
  try {
    const bound = await quic.start(quicPort);
    quicServer = quic;
    out(`[baya] BayaQUIC UDP transport listening on :${bound}`);
  } catch (error) {
    out(
      `[baya] BayaQUIC UDP port :${quicPort} unavailable (${error instanceof Error ? error.message : error}); falling back to WebSocket.`,
    );
  }
  // Before the control socket answers, so status knows where phones connect.
  stopTailnet = await startTailnet(hub, control);
  const info = await control.start();
  out(`[baya] Host ${info.pid} online; state ${BAYA_HOME}`);
  if (control.direct && process.stdout.isTTY && (await listPeers()).length === 0) {
    out("", "No phone is paired yet. Scan this code with the Baya app:");
    await printPairingCode(issuePendingPairToken());
  }
}

/**
 * Opens this host to phones on the owner's Tailscale account: they connect
 * through `tailscale serve`, and pair by typing this computer's name.
 */
async function startTailnet(hub: SessionHub, control: ControlServer): Promise<() => void> {
  const self = await tailnetSelf();
  const label = hostLabel();
  const port = tailnetPairPort(label);
  const identity = await getOrCreateEd25519Keypair();
  const server = new TailnetPairingServer(
    {
      label,
      name: `${hostname()} (${LABEL_NAMES[label]})`,
      key: Buffer.from(identity.publicKey).toString("base64"),
    },
    () => pairingUriFromWindow(),
    new DirectServer(hub),
  );
  try {
    await server.start(self, port);
  } catch (error) {
    out(`[baya] Direct endpoint unavailable: ${error instanceof Error ? error.message : error}`);
    return () => {};
  }
  const resolveDirect = async () => {
    const tailnet = self ? await directEndpoint(self, label) : null;
    if (tailnet) return tailnet;
    const candidates = discoverCandidateEndpoints({ localPort: port, label });
    return (
      candidates.find((url) => url.startsWith("https://")) ??
      candidates.find((url) => url.startsWith("http://")) ??
      null
    );
  };
  control.tailnetName = self?.name ?? null;
  control.direct = await resolveDirect();
  if (self) {
    out(
      control.direct
        ? `[baya] Phones reach this host at ${control.direct}; to pair, they type "${self.name}"`
        : `[baya] Phones need one route to reach this host: ${serveCommand(label)}`,
    );
  } else if (control.direct) {
    out(`[baya] Tailscale not active; VPN-free direct endpoint active at ${control.direct}`);
  } else {
    out("[baya] Tailscale is not running; run `baya tunnel` or connect on the same LAN.");
  }
  // Picks up a serve route or tunnel URL added while running.
  const routeCheck = setInterval(async () => {
    control.direct = await resolveDirect();
  }, 30_000);
  routeCheck.unref();
  return () => {
    clearInterval(routeCheck);
    server.close();
  };
}

/** Manages VPN-free HTTPS tunnel reachability (`cloudflared` quick tunnel or custom URL). */
async function tunnelCommand(args: ParsedArgs): Promise<void> {
  const sub = args.positionals[0];
  const label = hostLabel();
  const port = tailnetPairPort(label);
  if (sub === "clear" || sub === "stop") {
    saveTunnelUrl(null);
    out(ok("Cleared saved VPN-free tunnel URL."));
    return;
  }
  if (sub === "set") {
    const raw = args.positionals[1]?.trim();
    if (!raw || !/^https?:\/\//iu.test(raw)) {
      throw new Error("Pass an http:// or https:// base URL: `baya tunnel set https://...`");
    }
    saveTunnelUrl(raw);
    out(ok(`Saved VPN-free tunnel URL ${dim(raw)}`), hint("baya pair"));
    return;
  }
  if (sub === "status") {
    const current = readTunnelUrl();
    const candidates = discoverCandidateEndpoints({ localPort: port, quicPort: port + 1, label });
    out(
      current ? ok(`Tunnel URL: ${dim(current)}`) : dim("No VPN-free tunnel URL configured."),
      ...candidates.map((c) => dim(`  candidate: ${c}`)),
    );
    return;
  }
  await startBackground();
  out(dim(`Starting Cloudflare Quick Tunnel to 127.0.0.1:${port}…`));
  const handle = await startQuickTunnel(port, label);
  out(
    ok(`VPN-free tunnel online: ${bold(handle.url)}`),
    dim(`  Direct endpoint: ${handle.directUrl}`),
    dim("  All traffic stays end-to-end encrypted with Noise_IKpq (X25519 + ML-KEM-768)."),
    dim("  Press Ctrl+C to stop the tunnel."),
  );
  if ((await listPeers()).length === 0) {
    out("");
    await printPairingCode(await controlCall<PairInvite>("pair"));
  }
  await new Promise<void>((resolve) => {
    const stop = () => {
      handle.stop();
      resolve();
    };
    process.once("SIGINT", stop);
    process.once("SIGTERM", stop);
  });
}

// ── sessions ────────────────────────────────────────────────────────────────

async function status(args: ParsedArgs): Promise<void> {
  const current = await hostStatus();
  if (json(args)) return printJson(current ?? { running: false, sessions: [] });
  if (current) return printStatus(current);
  out(warn("Baya is not running"), hint("baya"));
}

async function open(args: ParsedArgs): Promise<void> {
  const cwd = await resolveDirectory(resolve(args.positionals[0] ?? process.cwd()));
  const agent = agentFlag(args) ?? defaultAgentId();
  if (!agent) throw new Error("No agent is set up. Add one: baya agents add <id> -- <command>");
  await startBackground();
  const opened = await controlCall<SessionStatus>("open", { cwd, agent });
  if (json(args)) return printJson(opened);
  out(
    ok(`Added ${bold(opened.title)} ${dim(`${agent} · ${cwd}`)}`),
    dim("  It shows up in the app now."),
  );
}

async function close(args: ParsedArgs): Promise<void> {
  const query = args.positionals[0];
  if (!query) throw new Error("Which session? Pass its id prefix or title (see `baya status`).");
  const current = await hostStatus();
  if (!current) throw new Error("Baya is not running: its sessions are in herdr.");
  const needle = query.toLowerCase();
  const session =
    current.sessions.find((s) => s.id.startsWith(query)) ??
    current.sessions.find((s) => s.title.toLowerCase().includes(needle));
  if (!session) throw new Error(`No session matches "${query}". See \`baya status\`.`);
  await controlCall("remove", { id: session.id });
  out(ok(`Closed ${bold(session.title || folderName(session.cwd))}`));
}

// ── host tools ──────────────────────────────────────────────────────────────

async function logs(args: ParsedArgs): Promise<void> {
  if (!existsSync(LOG_FILE)) return out(dim("No log yet. The background host writes it."));
  const follow = booleanFlag(args, "follow") || args.positionals.includes("-f");
  const size = statSync(LOG_FILE).size;
  await new Promise<void>((done) =>
    createReadStream(LOG_FILE, { start: Math.max(0, size - 16 * 1024) })
      .on("end", done)
      .pipe(process.stdout, { end: false }),
  );
  if (!follow) return;
  let position = size;
  watch(LOG_FILE, () => {
    let next: number;
    try {
      next = statSync(LOG_FILE).size;
    } catch {
      return;
    }
    if (next < position) position = 0;
    if (next === position) return;
    createReadStream(LOG_FILE, { start: position, end: next - 1 })
      .on("error", () => {})
      .pipe(process.stdout, { end: false });
    position = next;
  });
  await new Promise(() => {});
}

function autostart(args: ParsedArgs): void {
  const mode = args.positionals[0];
  if (mode === "on") {
    out(
      ok(
        installStartup({
          command: selfCommand(),
          cwd: resolve(process.cwd()),
          path: process.env["PATH"] ?? "",
          logDir: join(BAYA_HOME, "logs"),
        }),
      ),
    );
  } else if (mode === "off") {
    out(ok(uninstallStartup()));
  } else {
    throw new Error("Use `baya autostart on` or `baya autostart off`.");
  }
}

async function update(args: ParsedArgs): Promise<void> {
  const current = packageVersion();
  const release = await latestHostRelease();
  if (!release || compareVersions(release.version, current) <= 0) {
    return out(ok(`Baya ${current} is the newest release`));
  }
  if (booleanFlag(args, "check")) {
    return out(
      `${bold(release.version)} is available ${dim(`(this is ${current})`)} → baya update`,
    );
  }
  if (!packaged) {
    throw new Error(
      `Baya ${release.version} is out. This baya runs from source: update it with git pull and pnpm build.`,
    );
  }
  out(dim(`Downloading Baya ${release.version}…`));
  const installed = await installRelease(release, process.execPath, {
    verifyBinary: (staged) => smokeVerifyBinary(staged, release.version),
  });
  out(
    ok(
      `Installed ${release.version} (${installed.signed ? "signature verified" : "unsigned, checksum only"}); verifying host health…`,
    ),
  );
  const wasRunning = Boolean(await hostStatus());
  if (wasRunning) {
    writePendingUpdate({
      fromVersion: current,
      toVersion: release.version,
      executable: process.execPath,
      backup: `${process.execPath}.old`,
      startedAt: new Date().toISOString(),
    });
    await stopHost();
    let restarted: Awaited<ReturnType<typeof startBackground>> | null = null;
    try {
      restarted = await startBackground();
    } catch {
      restarted = null;
    }
    const healthy =
      restarted !== null &&
      (await verifyRunningHealth(async () => Boolean(await hostStatus()), {
        timeoutMs: 10_000,
        intervalMs: 500,
      }));
    if (!healthy || !restarted) {
      await stopHost().catch(() => {});
      const rolledBack = rollbackRelease(process.execPath);
      if (rolledBack) {
        await startBackground().catch(() => {});
        throw new Error(
          `Baya ${release.version} failed health check after restart; automatically rolled back to ${current}.`,
        );
      }
      throw new Error(`Baya ${release.version} failed health check after restart.`);
    }
    clearPendingUpdate();
    cleanUpAfterUpdate(process.execPath);
    await printStatus(restarted);
  } else {
    clearPendingUpdate();
    cleanUpAfterUpdate(process.execPath);
  }
}

// ── entry ───────────────────────────────────────────────────────────────────

async function main(): Promise<void> {
  const args = parseArgs(process.argv.slice(2));
  if (packaged) cleanUpAfterUpdate(process.execPath);
  switch (args.command) {
    case "hook":
      return hook(args);
    case "up":
      return up(args);
    case "serve": {
      const cwd = stringFlag(args, "cwd");
      if (cwd) {
        try {
          process.chdir(cwd);
        } catch {
          // Keep current working directory if unavailable.
        }
      }
      const log = stringFlag(args, "log");
      if (log) logTo(log);
      return runForeground();
    }
    case "start": {
      const current = await startBackground();
      return json(args) ? printJson(current) : printStatus(current);
    }
    case "stop":
      return out((await stopHost()) ? ok("Baya stopped") : dim("Baya was not running"));
    case "restart":
      await stopHost();
      return printStatus(await startBackground());
    case "status":
      return status(args);
    case "open":
      return open(args);
    case "close":
      return close(args);
    case "pair":
      return pairCommand(args, startBackground);
    case "devices":
      return devicesCommand(args, hostStatus);
    case "unpair":
      return unpairCommand(args, hostStatus);
    case "logs":
      return logs(args);
    case "doctor":
      return doctorCommand(args, hostStatus);
    case "agents":
      return agentsCommand(args);
    case "remote":
      return remoteCommand(args);
    case "tunnel":
      return tunnelCommand(args);
    case "relay": {
      const port = Number(stringFlag(args, "port") ?? "7482");
      const host = stringFlag(args, "host") ?? "0.0.0.0";
      if (!Number.isInteger(port) || port <= 0 || port > 65535) {
        throw new Error(`Invalid relay port: ${port}`);
      }
      const relay = new UdpRelayServer();
      const bound = await relay.start(port, host);
      out(ok(`Baya zero-trust UDP relay listening on udp://${host}:${bound}`));
      await new Promise<void>((resolve) => {
        const shutdown = () => {
          relay.close();
          resolve();
        };
        process.once("SIGINT", shutdown);
        process.once("SIGTERM", shutdown);
      });
      return;
    }
    case "autostart":
      return autostart(args);
    case "update":
      return update(args);
    case "help":
      return void process.stdout.write(HELP());
    case "version":
      return out(packageVersion());
    default: {
      const guess = suggest(args.command, COMMANDS);
      throw new Error(
        `Unknown command "${args.command}".${guess ? ` Did you mean \`baya ${guess}\`?` : ""} Run \`baya help\`.`,
      );
    }
  }
}

// `baya status | head` closes the pipe early; that is not an error.
process.stdout.on("error", (error: NodeJS.ErrnoException) => {
  if (error.code === "EPIPE") process.exit(0);
  throw error;
});

main().catch((error: unknown) => {
  process.stderr.write(`${red("×")} ${error instanceof Error ? error.message : String(error)}\n`);
  process.exitCode = 1;
});
