import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import type { SessionHub } from "../src/acp/hub.ts";
import type { Json } from "../src/acp/jsonrpc.ts";
import { PhoneConnection } from "../src/acp/phone.ts";
import type { PhoneLink } from "../src/acp/phone_link.ts";
import { BAYA_META, PROTOCOL_VERSION } from "../src/acp/schema.ts";
import { setTitleForSession } from "../src/herdr/aliases.ts";
import type { PaneHost } from "../src/herdr/app.ts";
import { PaneSession } from "../src/herdr/pane_session.ts";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const contract = JSON.parse(
  readFileSync(resolve(root, ".orchestration/contracts/acp_protocol_contract.json"), "utf8"),
) as {
  protocolVersion: number;
  metaKey: string;
  initializeCapabilities: Json;
  rpcMethods: string[];
  golden: { sessionInfo: Json; updates: Json[] };
};

describe("shared Host↔App ACP protocol contract", () => {
  it("matches every RPC method routed by PhoneConnection and phone_workspace", () => {
    const phoneSrc = readFileSync(resolve(root, "host/src/acp/phone.ts"), "utf8");
    const wsSrc = readFileSync(resolve(root, "host/src/acp/phone_workspace.ts"), "utf8");
    const routed = new Set<string>();
    for (const src of [phoneSrc, wsSrc]) {
      for (const m of src.matchAll(/case "([^"]+)":/gu)) {
        routed.add(m[1]!);
      }
    }
    expect([...routed].sort()).toEqual([...contract.rpcMethods].sort());
  });

  it("documents every contract method in PROTOCOL.md", () => {
    const doc = readFileSync(resolve(root, "PROTOCOL.md"), "utf8");
    const missing = (contract.rpcMethods as string[]).filter(
      (method) => !doc.includes(`\`${method}\``),
    );
    expect(missing).toEqual([]);
  });

  it("answers initialize, session/list, and _baya/rename in exact contract shape", async () => {
    expect(PROTOCOL_VERSION).toBe(contract.protocolVersion);
    expect(BAYA_META).toBe(contract.metaKey);

    const fakeApp = {
      available: async () => true,
      agents: async () => [],
      prompt: async () => {},
      sendText: async () => {},
      sendKeys: async () => {},
      screen: async () => "",
      size: async () => null,
      terminal: async () => null,
      start: async () => null,
      close: async () => {},
    } as unknown as PaneHost;
    const session = new PaneSession(
      {
        paneId: "contract:1",
        tabId: "t1",
        workspaceId: "w1",
        agent: "claude",
        cwd: "/tmp/contract-proj",
        title: "Contract test",
        status: "working",
        workspace: "main",
        session: null,
      },
      fakeApp,
      () => {},
    );

    const hub = {
      connect: () => {},
      disconnect: () => {},
      isPaired: () => true,
      seen: () => {},
      agents: async () => [{ id: "claude", name: "Claude Code", available: true }],
      list: () => [session],
      get: (id: string) => (id === session.id ? session : undefined),
      phoneDisconnected: () => {},
      close: async () => {},
    } as unknown as SessionHub;

    const replies: Json[] = [];
    const conn = new PhoneConnection({
      key: "phone-contract",
      hub,
      send: (msg) => replies.push(msg),
      sendData: async () => {},
      close: () => {},
    });

    const rpc = async (id: number, method: string, params: Json = {}): Promise<Json> => {
      const before = replies.length;
      conn.receive({ jsonrpc: "2.0", id, method, params });
      for (let i = 0; i < 100 && replies.length === before; i++) {
        await new Promise((r) => setTimeout(r, 5));
      }
      const reply = replies.find((r) => r["id"] === id);
      expect(reply).toBeDefined();
      return (reply?.["result"] ?? {}) as Json;
    };

    try {
      const init = await rpc(1, "initialize", { protocolVersion: 1 });
      expect(init["protocolVersion"]).toBe(contract.protocolVersion);
      expect(init["agentCapabilities"]).toEqual(contract.initializeCapabilities);
      expect(
        ((init["agentCapabilities"] as Json)["sessionCapabilities"] as Json)["resume"],
      ).toBeUndefined();

      const listed = await rpc(2, "session/list");
      const first = ((listed["sessions"] as Json[]) ?? [])[0]!;
      expect(Object.keys(first).sort()).toEqual(Object.keys(contract.golden.sessionInfo).sort());
      const meta = (first["_meta"] as Json)[contract.metaKey] as Json;
      const goldenMeta = (contract.golden.sessionInfo["_meta"] as Json)[contract.metaKey] as Json;
      expect(Object.keys(meta).sort()).toEqual(Object.keys(goldenMeta).sort());

      const renamed = await rpc(3, "_baya/rename", {
        sessionId: session.id,
        title: "Contract Renamed",
      });
      expect((renamed["session"] as Json)["title"]).toBe("Contract Renamed");
    } finally {
      conn.closed();
      session.destroy();
      setTitleForSession(session.id, null);
    }
  });

  it("resumes from a cursor instead of replaying, and replays on another epoch", async () => {
    const fakeApp = {
      available: async () => true,
      agents: async () => [],
      prompt: async () => {},
      sendText: async () => {},
      sendKeys: async () => {},
      screen: async () => "",
      size: async () => null,
      terminal: async () => null,
      start: async () => null,
      close: async () => {},
    } as unknown as PaneHost;
    const session = new PaneSession(
      {
        paneId: "contract:resume",
        tabId: "t1",
        workspaceId: "w1",
        agent: "claude",
        cwd: "/tmp/contract-resume",
        title: "Resume",
        status: "idle",
        workspace: "main",
        session: null,
      },
      fakeApp,
      () => {},
    );
    const notes: { method: string; params: Json }[] = [];
    const phone = {
      key: "phone-resume",
      notify: (method: string, params: Json) => notes.push({ method, params }),
      ask: () => ({ id: 1, result: Promise.resolve(null) }),
    } as unknown as PhoneLink;
    try {
      const first = await session.attach(phone, true);
      const firstMeta = (first["_meta"] as Json)[BAYA_META] as Json;
      const cursor = firstMeta["cursor"] as Json;
      expect(typeof cursor["epoch"]).toBe("string");
      expect(cursor["seq"]).toBe(0);

      session.rename("Resume after a drop");
      notes.length = 0;
      const second = await session.attach(phone, true, {
        epoch: cursor["epoch"],
        seq: cursor["seq"],
      });
      const secondMeta = (second["_meta"] as Json)[BAYA_META] as Json;
      expect(secondMeta["resumed"]).toBe(true);
      expect((secondMeta["cursor"] as Json)["seq"]).toBe(2);
      const caught = notes
        .filter((note) => note.method === "session/update")
        .map((note) => note.params["update"] as Json);
      const info = caught.find((update) => update["sessionUpdate"] === "session_info_update");
      expect(info?.["title"]).toBe("Resume after a drop");
      expect(caught.map((update) => update["sessionUpdate"])).toContain("queue_update");

      const other = await session.attach(phone, true, { epoch: "another-run", seq: 1 });
      expect(((other["_meta"] as Json)[BAYA_META] as Json)["resumed"]).toBeUndefined();
    } finally {
      session.destroy();
      setTitleForSession(session.id, null);
    }
  });
});
