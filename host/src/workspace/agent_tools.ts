/**
 * Discovers workspace & user slash commands, installed Skills, and configured
 * MCP servers so the phone can autocomplete `/` commands and inspect active
 * agent capabilities without leaking credentials or env vars.
 */
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, join } from "node:path";

export interface DiscoveredCommand {
  name: string;
  description: string;
  source: "builtin" | "command" | "skill";
}

export interface DiscoveredMcpServer {
  name: string;
  transport: "stdio" | "http";
  target: string;
  source: string;
  enabled: boolean;
}

export interface AgentToolsSnapshot {
  commands: DiscoveredCommand[];
  skills: DiscoveredCommand[];
  mcpServers: DiscoveredMcpServer[];
}

const BUILTIN_COMMANDS: DiscoveredCommand[] = [
  {
    name: "compact",
    description: "Compact conversation context to save tokens",
    source: "builtin",
  },
  { name: "clear", description: "Clear current conversation history", source: "builtin" },
  { name: "status", description: "Inspect current session and model status", source: "builtin" },
  { name: "usage", description: "Show token usage and quota", source: "builtin" },
  { name: "cost", description: "Display estimated session cost", source: "builtin" },
  { name: "plan", description: "Switch to step-by-step planning mode", source: "builtin" },
  { name: "review", description: "Review pending workspace changes", source: "builtin" },
  { name: "model", description: "Inspect or switch the active model", source: "builtin" },
  { name: "help", description: "Show available commands", source: "builtin" },
];

function readJsonSafe(path: string): Record<string, unknown> | null {
  try {
    if (!existsSync(path)) return null;
    const parsed = JSON.parse(readFileSync(path, "utf8")) as unknown;
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

function parseFrontmatter(text: string): { name?: string; description?: string } {
  const match = /^---\r?\n([\s\S]*?)\r?\n---/u.exec(text);
  if (!match) return {};
  const body = match[1] ?? "";
  const name = /^name:\s*["']?([^\r\n"']+)["']?/mu.exec(body)?.[1]?.trim();
  const description = /^description:\s*["']?([^\r\n"']+)["']?/mu.exec(body)?.[1]?.trim();
  return {
    ...(name ? { name } : {}),
    ...(description ? { description } : {}),
  };
}

function scanMarkdownCommands(dir: string, out: Map<string, DiscoveredCommand>): void {
  if (!existsSync(dir)) return;
  try {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (!entry.isFile() || !entry.name.endsWith(".md")) continue;
      const rawName = entry.name.slice(0, -3).trim();
      if (!rawName || out.has(rawName)) continue;
      const content = readFileSync(join(dir, entry.name), "utf8").slice(0, 2048);
      const fm = parseFrontmatter(content);
      const firstLine =
        fm.description ??
        content
          .replace(/^---[\s\S]*?---\s*/u, "")
          .split(/\r?\n/u)
          .map((l) => l.replace(/^#+\s*/u, "").trim())
          .find(Boolean) ??
        "Custom slash command";
      out.set(rawName, {
        name: rawName,
        description: firstLine.slice(0, 140),
        source: "command",
      });
    }
  } catch {
    // Ignore unreadable command directories.
  }
}

function scanSkillDirs(dir: string, out: Map<string, DiscoveredCommand>): void {
  if (!existsSync(dir)) return;
  try {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const skillFile = join(dir, entry.name, "SKILL.md");
      if (!existsSync(skillFile)) continue;
      const content = readFileSync(skillFile, "utf8").slice(0, 2048);
      const fm = parseFrontmatter(content);
      const name = (fm.name || entry.name).trim();
      if (!name || out.has(name)) continue;
      out.set(name, {
        name,
        description: (fm.description || `Skill: ${name}`).slice(0, 140),
        source: "skill",
      });
    }
  } catch {
    // Ignore unreadable skill directories.
  }
}

function addMcpMap(raw: unknown, source: string, out: Map<string, DiscoveredMcpServer>): void {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return;
  for (const [name, value] of Object.entries(raw as Record<string, unknown>)) {
    if (!value || typeof value !== "object" || Array.isArray(value)) continue;
    const cfg = value as Record<string, unknown>;
    const url = typeof cfg["url"] === "string" ? cfg["url"].trim() : "";
    const command = typeof cfg["command"] === "string" ? cfg["command"].trim() : "";
    let target = "";
    let transport: "stdio" | "http" = "stdio";
    if (url) {
      transport = "http";
      try {
        const parsed = new URL(url);
        target = `${parsed.protocol}//${parsed.host}${parsed.pathname}`;
      } catch {
        target = url.split("?")[0] ?? url;
      }
    } else if (command) {
      target = basename(command);
    }
    const disabled = cfg["disabled"] === true || cfg["enabled"] === false;
    out.set(`${source}:${name}`, {
      name,
      transport,
      target: target || "configured",
      source,
      enabled: !disabled,
    });
  }
}

function scanCodexTomlMcp(path: string, out: Map<string, DiscoveredMcpServer>): void {
  if (!existsSync(path)) return;
  try {
    const text = readFileSync(path, "utf8");
    const sectionRe = /^\[mcp_servers\.([^\]]+)\]\s*$/gmu;
    for (const match of text.matchAll(sectionRe)) {
      const name = match[1]!.replace(/^["']|["']$/gu, "").trim();
      const rest = text.slice((match.index ?? 0) + match[0].length);
      const nextSection = rest.search(/^\[/mu);
      const block = nextSection >= 0 ? rest.slice(0, nextSection) : rest;
      const url = /^\s*url\s*=\s*["']([^"']+)["']/mu.exec(block)?.[1];
      const command = /^\s*command\s*=\s*["']([^"']+)["']/mu.exec(block)?.[1];
      const disabled = /^\s*enabled\s*=\s*false\b/mu.test(block);
      out.set(`codex:${name}`, {
        name,
        transport: url ? "http" : "stdio",
        target: url ? (url.split("?")[0] ?? url) : command ? basename(command) : "codex",
        source: "codex",
        enabled: !disabled,
      });
    }
  } catch {
    // Ignore malformed config.toml.
  }
}

export function discoverAgentTools(cwd: string, home = homedir()): AgentToolsSnapshot {
  const commandMap = new Map<string, DiscoveredCommand>();
  for (const builtin of BUILTIN_COMMANDS) commandMap.set(builtin.name, builtin);
  scanMarkdownCommands(join(cwd, ".claude", "commands"), commandMap);
  scanMarkdownCommands(join(home, ".claude", "commands"), commandMap);

  const skillMap = new Map<string, DiscoveredCommand>();
  scanSkillDirs(join(cwd, ".agents", "skills"), skillMap);
  scanSkillDirs(join(cwd, ".claude", "skills"), skillMap);
  scanSkillDirs(join(home, ".agents", "skills"), skillMap);
  scanSkillDirs(join(home, ".claude", "skills"), skillMap);

  const mcpMap = new Map<string, DiscoveredMcpServer>();
  const projectMcp = readJsonSafe(join(cwd, ".mcp.json"));
  addMcpMap(projectMcp?.["mcpServers"], "workspace", mcpMap);

  const claudeJson = readJsonSafe(join(home, ".claude.json"));
  addMcpMap(claudeJson?.["mcpServers"], "claude", mcpMap);
  const projects = claudeJson?.["projects"];
  if (projects && typeof projects === "object" && !Array.isArray(projects)) {
    const projectEntry = (projects as Record<string, unknown>)[cwd];
    if (projectEntry && typeof projectEntry === "object" && !Array.isArray(projectEntry)) {
      addMcpMap((projectEntry as Record<string, unknown>)["mcpServers"], "claude-project", mcpMap);
    }
  }

  const geminiSettings = readJsonSafe(join(home, ".gemini", "settings.json"));
  addMcpMap(geminiSettings?.["mcpServers"], "gemini", mcpMap);

  scanCodexTomlMcp(join(home, ".codex", "config.toml"), mcpMap);

  return {
    commands: [...commandMap.values()],
    skills: [...skillMap.values()].sort((a, b) => a.name.localeCompare(b.name)),
    mcpServers: [...mcpMap.values()].sort((a, b) => a.name.localeCompare(b.name)),
  };
}
