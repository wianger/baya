import { randomUUID } from "node:crypto";
import { homedir, hostname } from "node:os";
import { PaneSession } from "../herdr/pane_session.ts";
import { PhoneTerminals } from "../herdr/phone_terminals.ts";
import { logOnce } from "../log_once.ts";
import { pairPhone } from "../pairing/service.ts";
import { collectObservability } from "../runtime/observability.ts";
import { packageVersion } from "../runtime/version.ts";
import { sunshineState } from "../screen/sunshine.ts";
import { directEndpoint, tailnetPairPort, tailnetSelf } from "../tailnet/pairing_server.ts";
import { transportStats } from "../transport/direct_server.ts";
import type { DataFrame } from "../transport/noise.ts";
import { punchQuicPeer, quicListenPort } from "../transport/quic_server.ts";
import { discoverCandidateEndpoints } from "../transport/tunnel.ts";
import { discoverAgentTools } from "../workspace/agent_tools.ts";
import { resolveDirectory } from "../workspace/directories.ts";
import { openDownload, uploads } from "../workspace/transfer.ts";
import type { Conversation, HubPhone, SessionHub } from "./hub.ts";
import { isObject, type Json, JsonRpcPeer, RpcError, type RpcId } from "./jsonrpc.ts";
import {
  handleWorkspaceMethod,
  numberParam,
  optionalNumber,
  optionalString,
  stringParam,
  UNHANDLED,
} from "./phone_workspace.ts";
import { BAYA_META, PROTOCOL_VERSION } from "./schema.ts";

const NOT_PAIRED = -32000;
const TAILNET_PROBE_TIMEOUT_MS = 150;
const TAILNET_CACHE_TTL_MS = 60_000;

let tailnetEndpointCache: { value: string | null; at: number } | null = null;
let tailnetEndpointInFlight: Promise<string | null> | null = null;

/**
 * Best-effort Tailnet endpoint lookup that never stalls `initialize` if the
 * local `tailscale` CLI is slow or unavailable. Refreshes in the background
 * and reuses the last known value within TTL.
 */
async function resolveTailnetEndpointFast(): Promise<string | null> {
  const now = Date.now();
  if (tailnetEndpointCache && now - tailnetEndpointCache.at < TAILNET_CACHE_TTL_MS) {
    return tailnetEndpointCache.value;
  }
  if (!tailnetEndpointInFlight) {
    tailnetEndpointInFlight = tailnetSelf()
      .then((self) => (self ? directEndpoint(self) : null))
      .catch(() => null)
      .then((value) => {
        tailnetEndpointCache = { value, at: Date.now() };
        tailnetEndpointInFlight = null;
        return value;
      });
  }
  let timer: NodeJS.Timeout | undefined;
  const timeout = new Promise<string | null>((resolve) => {
    timer = setTimeout(
      () => resolve(tailnetEndpointCache?.value ?? null),
      TAILNET_PROBE_TIMEOUT_MS,
    );
    timer.unref();
  });
  try {
    return await Promise.race([tailnetEndpointInFlight, timeout]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/**
 * One phone connection. To the phone, this computer is a single ACP agent
 * whose sessions run on whichever agent each was created with; Baya's own
 * features are `_baya/*` methods.
 */
export class PhoneConnection implements HubPhone {
  readonly key: string;
  private readonly hub: SessionHub;
  private readonly peer: JsonRpcPeer;
  private readonly closeSocket: (code: number, reason: string) => void;
  private initialized = false;
  private readonly sendData: (
    stream: number,
    offset: number,
    bytes: Buffer,
    buffer?: number,
  ) => Promise<void>;
  /** Downloads under way, by the phone's stream id. */
  private readonly downloads = new Set<number>();
  /** Owns this connection's half-sent uploads. */
  private readonly id = randomUUID();
  /** herdr-core's terminals, as this phone watches them. */
  private readonly terminals: PhoneTerminals;

  constructor(options: {
    key: string;
    hub: SessionHub;
    send: (message: Json) => void;
    close: (code: number, reason: string) => void;
    /** [buffer]: bytes the socket may hold before this waits. */
    sendData?: (stream: number, offset: number, bytes: Buffer, buffer?: number) => Promise<void>;
  }) {
    this.sendData =
      options.sendData ??
      (() => Promise.reject(new Error("This connection carries no file data.")));
    this.key = options.key;
    this.hub = options.hub;
    this.closeSocket = options.close;
    this.peer = new JsonRpcPeer({
      write: options.send,
      onRequest: (method, params) => this.timed(method, params),
      onNotification: (method, params) => this.handleNotification(method, params),
    });
    this.terminals = new PhoneTerminals({
      notify: (method, params) => this.notify(method, params as Json),
      sendData: (stream, offset, bytes, buffer) => this.sendData(stream, offset, bytes, buffer),
    });
    this.hub.connect(this);
  }

  get ready(): boolean {
    return this.initialized;
  }

  receive(message: unknown): void {
    this.peer.receive(message);
  }

  notify(method: string, params: Json): void {
    this.peer.notify(method, params);
  }

  ask(method: string, params: Json): { id: RpcId; result: Promise<unknown> } {
    const result = this.peer.request(method, params);
    return { id: this.peer.lastRequestId, result };
  }

  close(code: number, reason: string): void {
    this.closeSocket(code, reason);
  }

  /** File bytes for an upload. */
  receiveData(frame: DataFrame): void {
    if (!this.hub.isPaired(this.key)) return;
    uploads.data(this.id, frame.stream, frame.offset, frame.bytes, (uploadId, received, error) =>
      this.notify("_baya/upload_progress", { uploadId, received, ...(error ? { error } : {}) }),
    );
  }

  /** Streams a download, then says how it ended. */
  private async pump(stream: number, download: Awaited<ReturnType<typeof openDownload>>) {
    this.downloads.add(stream);
    let sent = 0;
    let error: string | undefined;
    try {
      sent = await download.pump(
        (offset, bytes) => this.sendData(stream, offset, bytes),
        () => !this.downloads.has(stream),
      );
    } catch (failure) {
      error = failure instanceof Error ? failure.message : String(failure);
    }
    if (!this.downloads.delete(stream)) return;
    this.notify("_baya/stream_end", {
      stream,
      size: download.size,
      sent,
      ...(error ? { error } : {}),
    });
  }

  /** The socket closed. */
  closed(): void {
    this.peer.close(new Error("The phone disconnected."));
    this.hub.disconnect(this);
    this.downloads.clear();
    uploads.detach(this.id);
    this.terminals.close();
  }

  /**
   * [handle], logging any request that takes over a second: what a phone
   * waited on, so "slow" is seen in the log, not guessed at.
   */
  private async timed(method: string, params: Json): Promise<unknown> {
    const started = performance.now();
    // One still not answered after 5 s is logged then, not only if it ends.
    const stuck = setTimeout(() => console.error(`[baya] still waiting ${method}`), 5000);
    stuck.unref?.();
    try {
      return await this.handle(method, params);
    } finally {
      clearTimeout(stuck);
      const took = Math.round(performance.now() - started);
      if (took > 1000 && !method.startsWith("session/prompt")) {
        console.error(`[baya] slow ${method} ${took}ms`);
      }
    }
  }

  private async handle(method: string, params: Json): Promise<unknown> {
    if (method === "_baya/pair") {
      const result = await pairPhone(this.key, params["token"], params["deviceName"]);
      await this.hub.refreshPeers();
      return result;
    }
    if (!this.hub.isPaired(this.key)) {
      logOnce(
        `unpaired:${this.key}`,
        `A phone that is not paired here tried to connect (key ${this.key.slice(0, 8)}…); pair it with: baya pair`,
      );
      throw new RpcError(NOT_PAIRED, "This phone is not paired with this computer.", {
        reason: "unpaired",
      });
    }
    switch (method) {
      case "initialize": {
        this.initialized = true;
        const device = bayaMeta(params)["device"];
        this.hub.seen(this.key, typeof device === "string" ? device : undefined);
        return this.initialize();
      }
      case "session/list":
        return {
          sessions: this.hub
            .list(typeof params["cwd"] === "string" ? params["cwd"] : undefined)
            .map((session) => session.info()),
          _meta: { [BAYA_META]: { workspaces: this.hub.workspaces } },
        };
      case "session/new": {
        const cwd = await resolveDirectory(stringParam(params, "cwd"));
        const meta = bayaMeta(params);
        const agent = typeof meta["agent"] === "string" ? meta["agent"] : undefined;
        // One of the agent's own conversations, reopened in its TUI.
        const adopted =
          typeof meta["agentSessionId"] === "string" ? meta["agentSessionId"] : undefined;
        if (
          adopted !== undefined &&
          (!adopted ||
            adopted.length > 128 ||
            !/^[A-Za-z0-9._-]+$/u.test(adopted) ||
            adopted === "." ||
            adopted === ".." ||
            adopted.includes(".."))
        ) {
          throw RpcError.invalidParams("Invalid agentSessionId.");
        }
        // Every conversation runs in herdr: the agent's own TUI, visible on
        // the computer, the chat read from its record. The phone's
        // workspace: its sessions share one space on the computer.
        const space = typeof meta["space"] === "string" ? meta["space"].trim() : "";
        const title = typeof meta["title"] === "string" ? meta["title"].trim() : "";
        const mode = typeof meta["mode"] === "string" ? meta["mode"].trim() : "";
        let conversation: Conversation | null = null;
        if (mode === "acp") {
          conversation = await this.hub.startHeadless(cwd, agent, adopted, title || undefined);
        } else {
          conversation = await this.hub.startInPane(
            cwd,
            agent,
            space || undefined,
            adopted,
            title || undefined,
          );
          // Automatic fallback to native headless ACP when Herdr is unavailable
          // (e.g. headless Linux servers or custom ACP-only agents).
          if (!conversation && (!agent || this.hub.definition(agent))) {
            conversation = await this.hub
              .startHeadless(cwd, agent, adopted, title || undefined)
              .catch(() => null);
          }
        }
        if (!conversation) {
          throw RpcError.invalidParams(
            "This agent can't start on this computer: start herdr, or pick an installed ACP agent.",
          );
        }
        const setup = await conversation.attach(this, Boolean(adopted));
        return { sessionId: conversation.id, ...setup };
      }
      case "session/load":
        return this.session(params).attach(this, true, bayaMeta(params)["resume"]);
      case "_baya/history_page": {
        const sess = this.session(params);
        if ("historyPage" in sess && typeof sess.historyPage === "function") {
          return sess.historyPage(
            numberParam(params, "beforeIndex"),
            optionalNumber(params, "limit") ?? 400,
          );
        }
        return { updates: [], earliestIndex: 0, totalUpdates: 0, hasMore: false };
      }
      case "session/prompt":
        return this.session(params).prompt(this, params);
      case "session/set_config_option":
        return this.session(params).setConfigOption(this, params);
      case "session/set_mode":
        return this.session(params).setMode(this, params);
      case "session/close":
        this.session(params).detach(this);
        return {};
      case "_baya/rename":
        this.session(params).rename(stringParam(params, "title"));
        return { session: this.session(params).info() };
      case "session/delete":
        await this.hub.close(this.session(params).id);
        return {};
      case "_baya/agent_sessions":
        return this.hub.agentSessions(
          params["agent"],
          await resolveDirectory(stringParam(params, "cwd")),
        );
      case "_baya/computer_sessions":
        return this.hub.computerSessions();
      case "_baya/upload_begin": {
        const stream = numberParam(params, "stream");
        const begun = await uploads.begin(this.key, this.session(params).record.cwd, {
          name: stringParam(params, "name"),
          size: numberParam(params, "size"),
          dir: optionalString(params, "dir"),
        });
        try {
          await uploads.attach(this.key, begun.uploadId, this.id, stream);
        } catch (error) {
          await uploads.cancel(this.key, begun.uploadId).catch(() => {});
          throw error;
        }
        return begun;
      }
      case "_baya/upload_resume":
        return uploads.attach(
          this.key,
          stringParam(params, "uploadId"),
          this.id,
          numberParam(params, "stream"),
        );
      case "_baya/upload_finish":
        return uploads.finish(this.key, stringParam(params, "uploadId"));
      case "_baya/upload_cancel":
        await uploads.cancel(this.key, stringParam(params, "uploadId"));
        return {};
      case "_baya/download_open": {
        const stream = numberParam(params, "stream");
        if (this.downloads.has(stream)) {
          throw RpcError.invalidParams("That download stream id is already in use.");
        }
        const download = await openDownload(
          this.session(params).record.cwd,
          stringParam(params, "path"),
          optionalNumber(params, "offset") ?? 0,
        );
        // After the reply: the phone listens for the stream before asking.
        setImmediate(() => void this.pump(stream, download));
        return { name: download.name, size: download.size };
      }
      case "_baya/stream_close":
        this.downloads.delete(numberParam(params, "stream"));
        return {};
      case "_baya/terminal_list":
        return this.terminals.list();
      case "_baya/terminal_run": {
        // Opened from a session: in its folder, in its herdr-app space.
        const from = optionalString(params, "sessionId");
        const session = from ? this.hub.get(from) : undefined;
        const paneSession = session instanceof PaneSession ? session : undefined;
        const space = paneSession
          ? ((await paneSession.terminal().catch(() => null))?.["labels"] as Json | undefined)?.[
              "herdr.space"
            ]
          : undefined;
        const cwd = optionalString(params, "cwd") ?? session?.record.cwd;
        // At the computer's size, as the agent beside it: shown there at
        // that size, and on the phone the same.
        const size =
          params["cols"] && params["rows"] ? null : ((await paneSession?.size()) ?? null);
        return this.terminals.run({
          ...params,
          ...(cwd ? { cwd: await resolveDirectory(cwd) } : {}),
          ...(typeof space === "string" ? { space } : {}),
          ...(size ?? {}),
        });
      }
      case "_baya/ping":
        return {
          ts: Date.now(),
          transport: transportStats(),
        };
      case "_baya/p2p_punch": {
        const address = stringParam(params, "address");
        const port = numberParam(params, "port");
        return (await punchQuicPeer(address, port)) as unknown as Json;
      }
      case "_baya/observability":
        return collectObservability(this.hub, {
          forceQuotas: params["force"] === true,
        }) as unknown as Json;
      case "_baya/agent_tools": {
        const sid = optionalString(params, "sessionId");
        const sess = sid ? this.hub.get(sid) : undefined;
        const rawCwd = optionalString(params, "cwd") ?? sess?.record.cwd ?? homedir();
        const cwd = await resolveDirectory(rawCwd).catch(() => rawCwd);
        return discoverAgentTools(cwd) as unknown as Json;
      }
      case "_baya/question_answer": {
        const answer = params["answer"];
        this.hub.answer(
          stringParam(params, "id"),
          answer && typeof answer === "object" ? (answer as Json) : {},
        );
        return {};
      }
      case "_baya/session_to_window": {
        const moved = await this.hub.moveToWindow(stringParam(params, "sessionId"));
        return { sessionId: moved.id };
      }
      case "_baya/pane_screen":
        return this.pane(params).screen();
      case "_baya/pane_input": {
        const keys = Array.isArray(params["keys"])
          ? params["keys"].filter((key): key is string => typeof key === "string")
          : [];
        await this.pane(params).input(optionalString(params, "text"), keys);
        this.hub.refreshPanesSoon(250);
        return {};
      }
      case "_baya/terminal_session": {
        // Its terminal is its pane: a herdr-core terminal streams to the
        // phone (colours, live); a pane of herdr's own shows its screen.
        const sess = this.session(params);
        if (!(sess instanceof PaneSession)) {
          const shell = await this.terminals.run({ cwd: sess.record.cwd }).catch(() => null);
          return shell ? { available: true, terminal: shell } : { available: false };
        }
        const terminal = await sess.terminal().catch(() => null);
        // Watched as it is: the computer's window keeps its size.
        return terminal
          ? { available: true, terminal, observe: true }
          : { available: true, pane: true };
      }
      case "_baya/terminal_attach":
        return this.terminals.attach(params);
      case "_baya/terminal_detach":
        this.terminals.detach(numberParam(params, "stream"));
        return {};
      case "_baya/terminal_read":
        return this.terminals.read(stringParam(params, "terminal"), params["lines"]);
      case "_baya/terminal_close":
        return this.terminals.end(stringParam(params, "terminal"));
      default: {
        const delegated = await handleWorkspaceMethod(
          method,
          params,
          () => this.session(params).record.cwd,
          { key: this.key, isPaired: () => this.hub.isPaired(this.key) },
        );
        if (delegated !== UNHANDLED) return delegated;
        throw RpcError.methodNotFound(method);
      }
    }
  }

  private handleNotification(method: string, params: Json): void {
    if (!this.hub.isPaired(this.key)) return;
    // Keys and sizes: nothing waits on a reply.
    if (method === "_baya/terminal_input") {
      this.terminals.input(params["stream"], params["data"]);
      return;
    }
    if (method === "_baya/terminal_resize") {
      this.terminals.resize(params["stream"], params["cols"], params["rows"]);
      return;
    }
    if (method === "session/cancel") {
      const id = params["sessionId"];
      if (typeof id === "string") this.hub.get(id)?.cancel();
    }
  }

  private async initialize(): Promise<Json> {
    const [screen, agents, tailnetEndpoint] = await Promise.all([
      sunshineState().then((s) => s.ready),
      this.hub.agents(),
      resolveTailnetEndpointFast(),
    ]);
    const endpoints = discoverCandidateEndpoints({
      tailnetEndpoint,
      localPort: tailnetPairPort(),
      quicPort: quicListenPort(),
    });
    return {
      protocolVersion: PROTOCOL_VERSION,
      agentInfo: { name: "baya", title: "Baya", version: packageVersion() },
      agentCapabilities: {
        loadSession: true,
        // Each session answers for its own agent in `_meta.baya.promptCapabilities`.
        promptCapabilities: { image: true, audio: false, embeddedContext: false },
        sessionCapabilities: { list: {}, close: {}, delete: {} },
      },
      authMethods: [],
      _meta: {
        [BAYA_META]: {
          hostname: hostname(),
          // Whether this computer's screen can be controlled from the phone.
          screen,
          endpoints,
          agents: agents.map(({ id, name, available }) => ({
            id,
            name,
            available,
          })),
        },
      },
    };
  }

  private pane(params: Json): PaneSession {
    const session = this.session(params);
    if (!(session instanceof PaneSession)) {
      throw RpcError.invalidParams("This session doesn't run in a herdr pane.");
    }
    return session;
  }

  private session(params: Json): Conversation {
    const id = stringParam(params, "sessionId");
    const session = this.hub.get(id);
    if (!session) throw RpcError.notFound("This session no longer exists on the computer.");
    return session;
  }
}

function bayaMeta(params: Json): Json {
  const meta = params["_meta"];
  const baya = isObject(meta) ? meta[BAYA_META] : undefined;
  return isObject(baya) ? baya : {};
}
