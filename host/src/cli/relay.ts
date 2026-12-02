import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { BAYA_HOME } from "../config.ts";
import {
  formatRelayUrl,
  parseRelayEndpoint,
  readRelayUrl,
  saveRelayUrl,
  UdpRelayServer,
} from "../transport/udp_relay.ts";
import { type ParsedArgs, stringFlag } from "./args.ts";
import { dim, hint, ok, out } from "./ui.ts";

export interface RelayConfigResult {
  action: "set" | "clear" | "status";
  url: string | null;
  source?: "env" | "file" | null;
}

/**
 * Configures or inspects the Host's zero-trust stateless UDP relay (`~/.baya/relay.json`).
 * Supports `set <host:port>`, `off` / `clear`, and `status`.
 */
export function runRelayConfig(
  sub: string,
  value: string | undefined,
  bayaHome = BAYA_HOME,
): RelayConfigResult {
  if (sub === "off" || sub === "clear") {
    saveRelayUrl(null, bayaHome);
    return { action: "clear", url: null, source: null };
  }
  if (sub === "set") {
    const raw = value?.trim();
    const parsed = parseRelayEndpoint(raw);
    if (!raw || !parsed) {
      throw new Error(
        "Pass a relay host:port or baya-relay://host:port URL: `baya relay set relay.example.com:7482`",
      );
    }
    const formatted = formatRelayUrl(parsed.host, parsed.port);
    saveRelayUrl(formatted, bayaHome);
    return { action: "set", url: formatted, source: "file" };
  }
  if (sub === "status") {
    const fromEnv = parseRelayEndpoint(process.env["BAYA_RELAY_URL"]);
    if (fromEnv) {
      return {
        action: "status",
        url: formatRelayUrl(fromEnv.host, fromEnv.port),
        source: "env",
      };
    }
    const path = join(bayaHome, "relay.json");
    let fileUrl: string | null = null;
    if (existsSync(path)) {
      try {
        const parsed = JSON.parse(readFileSync(path, "utf8")) as { url?: unknown };
        const ep = parseRelayEndpoint(typeof parsed.url === "string" ? parsed.url : undefined);
        if (ep) fileUrl = formatRelayUrl(ep.host, ep.port);
      } catch {
        fileUrl = null;
      }
    }
    return {
      action: "status",
      url: fileUrl ?? readRelayUrl(bayaHome),
      source: fileUrl ? "file" : null,
    };
  }
  throw new Error(
    `Unknown relay subcommand "${sub}". Use \`baya relay [set <host:port>|off|status|--port 7482]\`.`,
  );
}

/** CLI handler for `baya relay` (client configuration OR standalone stateless UDP relay server). */
export async function relayCommand(args: ParsedArgs): Promise<void> {
  const sub = args.positionals[0];
  if (sub === "set" || sub === "off" || sub === "clear" || sub === "status") {
    const result = runRelayConfig(sub, args.positionals[1]);
    if (result.action === "clear") {
      out(ok("Cleared saved UDP relay endpoint."), hint("baya restart"));
      return;
    }
    if (result.action === "set") {
      out(
        ok(`Saved zero-trust UDP relay ${dim(result.url ?? "")}`),
        dim(
          "  Traffic stays end-to-end encrypted with Noise_IKpq; the relay never sees plaintext.",
        ),
        hint("baya restart"),
      );
      return;
    }
    out(
      result.url
        ? ok(
            `UDP relay: ${dim(result.url)}${result.source === "env" ? dim(" (from BAYA_RELAY_URL)") : ""}`,
          )
        : dim("No UDP relay configured. Run `baya relay set <host:port>` to add one."),
    );
    return;
  }
  if (sub && !sub.startsWith("-")) {
    throw new Error(
      `Unknown relay subcommand "${sub}". Use \`baya relay [set <host:port>|off|status|--port 7482]\`.`,
    );
  }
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
}
