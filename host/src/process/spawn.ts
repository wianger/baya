import { type ChildProcess, execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";

interface SpawnTarget {
  command: string;
  prefixArgs: string[];
}

interface SpawnPlan extends SpawnTarget {
  shellWrapper: boolean;
  windowsVerbatimArguments: boolean;
}

const WINDOWS_EXECUTABLE_EXTENSIONS = [".exe", ".cmd", ".bat", ".com"];
const CMD_UNSAFE = /[\0\r\n]/u;
const CMD_META = /[\s"&|<>^%!()]/u;

/**
 * Escapes one argument for `cmd.exe /d /s /c` so batch metacharacters
 * (`& | < > ^ % ! ( ) "`) cannot inject extra commands or expand env vars.
 */
function escapeCmdArg(arg: string): string {
  if (CMD_UNSAFE.test(arg)) {
    throw new Error("Command arguments cannot contain NUL or newline characters.");
  }
  if (arg === "") return '""';
  if (!CMD_META.test(arg)) return arg;
  // Caret-escaping outside quotes disables every cmd.exe operator and prevents
  // %VAR% / !VAR! expansion (which still occurs inside double quotes).
  return arg.replace(/([&|<>^%!()"\s])/gu, "^$1");
}

function quotedWindowsCommand(command: string, args: string[]): string {
  if (CMD_UNSAFE.test(command) || /["&|<>^%!]/u.test(command)) {
    throw new Error("Command path contains unsupported batch characters.");
  }
  return [`"${command}"`, ...args.map(escapeCmdArg)].join(" ");
}

function resolveExecutable(
  executable: string,
  platform: NodeJS.Platform = process.platform,
): string {
  if (platform !== "win32") return executable;
  if (executable.includes("\\") || executable.includes("/") || /\.[a-z0-9]+$/iu.test(executable)) {
    return executable;
  }
  try {
    const matches = execFileSync("where", [executable], { encoding: "utf8" })
      .split(/\r?\n/u)
      .map((line) => line.trim())
      .filter(Boolean);
    return (
      matches.find((match) =>
        WINDOWS_EXECUTABLE_EXTENSIONS.some((extension) => match.toLowerCase().endsWith(extension)),
      ) ??
      matches[0] ??
      executable
    );
  } catch {
    return executable;
  }
}

function npmShimTarget(commandPath: string): string | null {
  try {
    const content = readFileSync(commandPath, "utf8");
    const match = content.match(/"%dp0%\\([^"]+\.[cm]?js)"/iu);
    if (!match?.[1]) return null;
    const target = join(dirname(commandPath), match[1]);
    return existsSync(target) ? target : null;
  } catch {
    return null;
  }
}

function resolveSpawnTarget(
  executable: string,
  platform: NodeJS.Platform = process.platform,
  nodeExecutable = process.execPath,
): SpawnTarget {
  const resolved = resolveExecutable(executable, platform);
  if (platform !== "win32" || !/\.(cmd|bat)$/iu.test(resolved)) {
    return { command: resolved, prefixArgs: [] };
  }
  const jsTarget = npmShimTarget(resolved);
  return jsTarget
    ? { command: nodeExecutable, prefixArgs: [jsTarget] }
    : { command: resolved, prefixArgs: [] };
}

export function spawnPlan(
  executable: string,
  args: string[],
  platform: NodeJS.Platform = process.platform,
  comSpec = process.env["ComSpec"]?.trim() || "cmd.exe",
): SpawnPlan {
  const target = resolveSpawnTarget(executable, platform);
  const allArgs = [...target.prefixArgs, ...args];
  if (platform === "win32" && /\.(cmd|bat)$/iu.test(target.command)) {
    const line = quotedWindowsCommand(target.command, allArgs);
    return {
      command: comSpec,
      prefixArgs: ["/d", "/s", "/c", `"${line}"`],
      shellWrapper: true,
      windowsVerbatimArguments: true,
    };
  }
  return {
    command: target.command,
    prefixArgs: allArgs,
    shellWrapper: false,
    windowsVerbatimArguments: false,
  };
}

export function terminateChild(child: ChildProcess | null, forceAfterMs = 3_000): void {
  if (!child || child.killed || child.exitCode !== null) return;
  try {
    child.kill("SIGTERM");
  } catch {
    return;
  }
  const timer = setTimeout(() => {
    if (child.exitCode === null && child.signalCode === null) {
      try {
        child.kill("SIGKILL");
      } catch {
        // Already gone.
      }
    }
  }, forceAfterMs);
  timer.unref?.();
  child.once("exit", () => clearTimeout(timer));
}
