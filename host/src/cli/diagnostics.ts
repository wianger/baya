import { hostname } from "node:os";
import {
  AGENT_ID,
  type AgentDefinition,
  BAYA_HOME,
  defaultAgentId,
  loadConfig,
  saveConfig,
  splitEnv,
} from "../config.ts";
import type { HostStatus } from "../control/protocol.ts";
import { getOrCreateEd25519Keypair, listPeers } from "../pairing/storage.ts";
import { packageVersion } from "../runtime/version.ts";
import { installSunshine, sunshineLogin, sunshineState } from "../screen/sunshine.ts";
import { directEndpoint, hostLabel, serveCommand, tailnetSelf } from "../tailnet/pairing_server.ts";
import { findExecutable } from "../workspace/directories.ts";
import { booleanFlag, type ParsedArgs, stringFlag } from "./args.ts";
import { bold, cyan, dim, fail, green, hint, ok, out, table, warn, yellow } from "./ui.ts";

const SUNSHINE_HINT: Record<string, string> = {
  not_windows: "Remote control streams a Windows screen: run Baya on Windows",
  not_installed: "Sunshine is not installed",
  not_running: "Sunshine is installed but not running",
  foreign_account: "Sunshine has an account Baya does not know",
};

function json(args: ParsedArgs): boolean {
  return booleanFlag(args, "json");
}

function printJson(value: unknown): void {
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`);
}

async function agentStatuses(): Promise<
  Array<AgentDefinition & { available: boolean; default: boolean }>
> {
  const config = loadConfig();
  const fallback = defaultAgentId(config);
  return Promise.all(
    config.agents.map(async (agent) => ({
      ...agent,
      available: (await findExecutable(agent.command[0]!)) !== null,
      default: agent.id === fallback,
    })),
  );
}

export async function doctorCommand(
  args: ParsedArgs,
  hostStatus: () => Promise<HostStatus | null>,
): Promise<void> {
  const [agentList, peers, host, self, identityError, hc, sunshine] = await Promise.all([
    agentStatuses(),
    listPeers(),
    hostStatus(),
    tailnetSelf(),
    getOrCreateEd25519Keypair().then(
      () => null,
      (error: unknown) => (error instanceof Error ? error.message : String(error)),
    ),
    findExecutable("hc"),
    sunshineState(),
  ]);
  const direct = self ? await directEndpoint(self) : null;
  if (json(args)) {
    return printJson({
      version: packageVersion(),
      hostname: hostname(),
      node: process.version,
      state_directory: BAYA_HOME,
      tailscale: self ? { name: self.name, direct } : null,
      identity: identityError ? { ok: false, error: identityError } : { ok: true },
      host: host ? { online: true, pid: host.pid } : { online: false },
      paired_devices: peers.length,
      herdr: hc,
      remote_control: sunshine,
      agents: agentList,
    });
  }
  const lines = [
    dim(`Baya ${packageVersion()} · Node ${process.version} · ${hostname()} · ${BAYA_HOME}`),
    "",
    identityError ? fail(`Identity unreadable: ${identityError}`) : ok("Identity ready"),
  ];
  lines.push(host ? ok(`Host running ${dim(`pid ${host.pid}`)}`) : warn("Host not running"));
  if (!host) lines.push(hint("baya"));
  if (direct) {
    lines.push(ok(`Phones reach it at ${dim(direct)}`));
  } else if (self) {
    const where = hostLabel() === "wsl" ? "on Windows" : "on this computer";
    lines.push(
      fail("Tailscale is on, but does not route to this host"),
      hint(`${where}, once: ${serveCommand()}`),
    );
  } else {
    lines.push(
      fail("Tailscale is not running"),
      hint("phones reach Baya over Tailscale: https://tailscale.com/download"),
    );
  }
  lines.push(peers.length ? ok(`${peers.length} phone(s) paired`) : warn("No phone paired"));
  if (!peers.length) lines.push(hint("baya pair"));
  if (hc) {
    lines.push(ok(`Terminals on the phone through herdr-core ${dim(hc)}`));
  } else {
    lines.push(
      warn("herdr-core is not installed: phones cannot open terminals here"),
      hint(
        process.platform === "win32"
          ? 'powershell -c "irm https://releases.herdr.dev/core/install.ps1 | iex"'
          : "curl -fsSL https://releases.herdr.dev/core/install.sh | sh",
      ),
    );
  }
  if (sunshine.ready) {
    lines.push(ok("Remote control through Sunshine"));
  } else if (sunshine.reason !== "not_windows") {
    lines.push(warn(`Remote control: ${SUNSHINE_HINT[sunshine.reason]}`));
    if (sunshine.reason === "not_installed") lines.push(hint("baya remote install"));
    if (sunshine.reason === "foreign_account")
      lines.push(hint("baya remote login <user> <password>"));
  }
  for (const agent of agentList) {
    lines.push(
      agent.available
        ? ok(`${agent.name} ${dim(agent.command.join(" "))}`)
        : warn(`${agent.name}: ${bold(agent.command[0]!)} is not on PATH`),
    );
  }
  if (agentList.length === 0) {
    lines.push(fail("No agent set up"), hint("baya agents add <id> -- <command that speaks ACP>"));
  }
  out(...lines);
}

export async function remoteCommand(args: ParsedArgs): Promise<void> {
  const [action, user, password] = args.positionals;
  switch (action) {
    case undefined: {
      const state = await sunshineState();
      if (json(args)) return printJson(state);
      if (state.ready) return out(ok("The phone can control this screen through Sunshine"));
      out(warn(SUNSHINE_HINT[state.reason] ?? state.reason));
      if (state.reason === "not_installed") out(hint("baya remote install"));
      if (state.reason === "foreign_account") out(hint("baya remote login <user> <password>"));
      return;
    }
    case "install": {
      if (process.platform !== "win32") throw new Error(SUNSHINE_HINT["not_windows"]);
      await installSunshine();
      const state = await sunshineState();
      return out(
        state.ready
          ? ok("Sunshine is ready: the phone can control this screen")
          : warn(SUNSHINE_HINT[state.reason] ?? state.reason),
      );
    }
    case "login": {
      if (!user || !password) throw new Error("Use: baya remote login <user> <password>");
      if (!(await sunshineLogin(user, password)))
        throw new Error("Sunshine did not accept that account.");
      return out(ok("Baya uses this Sunshine account now"));
    }
    default:
      throw new Error("Use `baya remote`, `baya remote install` or `baya remote login`.");
  }
}

export async function agentsCommand(args: ParsedArgs): Promise<void> {
  const [action, id] = args.positionals;
  const config = loadConfig();
  switch (action) {
    case undefined: {
      const list = await agentStatuses();
      if (json(args)) return printJson(list);
      if (list.length === 0) {
        return out(
          warn("No agent set up"),
          hint("baya agents add <id> [--name <name>] -- <command that speaks ACP>"),
        );
      }
      return out(
        ...table(
          list.map((agent) => [
            agent.available ? green("✓") : yellow("–"),
            bold(agent.id),
            agent.name,
            dim(
              [
                ...Object.entries(agent.env ?? {}).map(([key, value]) => `${key}=${value}`),
                ...agent.command,
              ].join(" "),
            ),
            agent.default ? cyan("default") : "",
          ]),
        ),
      );
    }
    case "add": {
      if (!id || !AGENT_ID.test(id)) {
        throw new Error("Give the agent a short id: lowercase letters, digits, - or _.");
      }
      const { env, command } = splitEnv(args.passthrough);
      if (command.length === 0) {
        throw new Error(`Put the command after --, e.g. baya agents add ${id} -- my-agent --acp`);
      }
      const name = stringFlag(args, "name") ?? id;
      const entry = { id, name, command, ...(Object.keys(env).length > 0 ? { env } : {}) };
      const others = config.agents.filter((agent) => agent.id !== id);
      saveConfig({ ...config, agents: [...others, entry] });
      out(ok(`${others.length < config.agents.length ? "Updated" : "Added"} ${bold(name)}`));
      if (!(await findExecutable(command[0]!))) out(warn(`${command[0]} is not on PATH yet`));
      return;
    }
    case "remove": {
      if (!id || !config.agents.some((agent) => agent.id === id)) {
        throw new Error(`No agent named "${id ?? ""}". See \`baya agents\`.`);
      }
      const { defaultAgent, ...rest } = config;
      saveConfig({
        ...rest,
        agents: config.agents.filter((agent) => agent.id !== id),
        ...(defaultAgent && defaultAgent !== id ? { defaultAgent } : {}),
      });
      return out(ok(`Removed ${bold(id)}; its sessions stay until you close them.`));
    }
    case "default": {
      if (!id || !config.agents.some((agent) => agent.id === id)) {
        throw new Error(`No agent named "${id ?? ""}". See \`baya agents\`.`);
      }
      saveConfig({ ...config, defaultAgent: id });
      return out(ok(`New sessions use ${bold(id)} unless you pick another.`));
    }
    default:
      throw new Error("Use `baya agents`, `baya agents add`, `remove` or `default`.");
  }
}
