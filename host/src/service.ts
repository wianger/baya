import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, win32 } from "node:path";

/**
 * Per-user login startup for the resident host. No platform needs admin
 * rights: Windows uses a per-user Scheduled Task (falling back to the HKCU
 * Run key if Task Scheduler is blocked by policy), Linux a systemd user unit,
 * and macOS a LaunchAgent. Every platform restarts the host on crash.
 */
interface StartupTarget {
  /** Runs Baya: the executable, or Node and the script. */
  command: string[];
  cwd: string;
  /** PATH for the service, so it finds the agents' commands. */
  path: string;
  logDir: string;
}

export const BAYA_RUN_KEY = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
export const BAYA_RUN_VALUE = "BayaHost";
export const BAYA_TASK_NAME = "BayaHost";
const SYSTEMD_UNIT = "baya.service";
const LAUNCHD_LABEL = "dev.baya.host";

export function installStartup(target: StartupTarget): string {
  switch (process.platform) {
    case "win32": {
      const systemRoot = process.env["SystemRoot"] || "C:\\Windows";
      const xmlPath = join(tmpdir(), `baya-task-${process.pid}.xml`);
      try {
        const taskXml = buildWindowsTaskXml({ ...target, systemRoot });
        // Windows Task Scheduler imports UTF-16LE XML cleanly for non-ASCII paths.
        writeFileSync(xmlPath, Buffer.from(`\uFEFF${taskXml}`, "utf16le"));
        run("schtasks.exe", ["/Create", "/TN", BAYA_TASK_NAME, "/XML", xmlPath, "/F"]);
        // Remove any legacy HKCU Run entry so Baya does not double-launch.
        spawnSync("reg.exe", ["DELETE", BAYA_RUN_KEY, "/V", BAYA_RUN_VALUE, "/F"], {
          windowsHide: true,
        });
        return `Installed the per-user ${BAYA_TASK_NAME} Windows Scheduled Task (auto-restart enabled).`;
      } catch {
        // Fallback if Task Scheduler is disabled by corporate Group Policy.
        run("reg.exe", [
          "ADD",
          BAYA_RUN_KEY,
          "/V",
          BAYA_RUN_VALUE,
          "/T",
          "REG_SZ",
          "/D",
          buildWindowsStartupCommand({ ...target, systemRoot }),
          "/F",
        ]);
        return "Installed the per-user BayaHost Windows startup entry.";
      } finally {
        rmSync(xmlPath, { force: true });
      }
    }
    case "linux": {
      const unit = systemdUnitPath();
      mkdirSync(dirname(unit), { recursive: true });
      writeFileSync(unit, buildSystemdUnit(target));
      run("systemctl", ["--user", "daemon-reload"]);
      run("systemctl", ["--user", "enable", "--now", SYSTEMD_UNIT]);
      return (
        `Installed and started ${SYSTEMD_UNIT} (systemd user unit). ` +
        "Run `loginctl enable-linger` to keep it running while logged out."
      );
    }
    case "darwin": {
      const plist = launchAgentPath();
      mkdirSync(dirname(plist), { recursive: true });
      mkdirSync(target.logDir, { recursive: true });
      spawnSync("launchctl", ["bootout", launchdDomain(), plist]);
      writeFileSync(plist, buildLaunchAgentPlist(target));
      run("launchctl", ["bootstrap", launchdDomain(), plist]);
      return `Installed and started the ${LAUNCHD_LABEL} LaunchAgent.`;
    }
    default:
      throw new Error(`Login startup is not supported on ${process.platform}.`);
  }
}

export function uninstallStartup(): string {
  switch (process.platform) {
    case "win32": {
      let removed = false;
      const taskQuery = spawnSync("schtasks.exe", ["/Query", "/TN", BAYA_TASK_NAME], {
        windowsHide: true,
      });
      if (taskQuery.status === 0) {
        run("schtasks.exe", ["/Delete", "/TN", BAYA_TASK_NAME, "/F"]);
        removed = true;
      }
      const runQuery = spawnSync("reg.exe", ["QUERY", BAYA_RUN_KEY, "/V", BAYA_RUN_VALUE], {
        windowsHide: true,
      });
      if (runQuery.status === 0) {
        run("reg.exe", ["DELETE", BAYA_RUN_KEY, "/V", BAYA_RUN_VALUE, "/F"]);
        removed = true;
      }
      if (!removed) return "The BayaHost Windows startup entry is not installed.";
      return "Removed the BayaHost Windows startup task.";
    }
    case "linux": {
      const unit = systemdUnitPath();
      if (!existsSync(unit)) return `${SYSTEMD_UNIT} is not installed.`;
      spawnSync("systemctl", ["--user", "disable", "--now", SYSTEMD_UNIT]);
      rmSync(unit);
      run("systemctl", ["--user", "daemon-reload"]);
      return `Removed ${SYSTEMD_UNIT}.`;
    }
    case "darwin": {
      const plist = launchAgentPath();
      if (!existsSync(plist)) return `The ${LAUNCHD_LABEL} LaunchAgent is not installed.`;
      spawnSync("launchctl", ["bootout", launchdDomain(), plist]);
      rmSync(plist);
      return `Removed the ${LAUNCHD_LABEL} LaunchAgent.`;
    }
    default:
      throw new Error(`Login startup is not supported on ${process.platform}.`);
  }
}

/**
 * The Run key starts Baya in a headless console (`conhost.exe --headless`,
 * Windows 10 1903 and later): no window at login, none that flashes for the
 * agents and their tools, and no script host in between.
 */
export function buildWindowsStartupCommand(
  input: Pick<StartupTarget, "command" | "cwd" | "logDir"> & { systemRoot: string },
): string {
  const conhost = win32.join(input.systemRoot, "System32", "conhost.exe");
  return [
    conhost,
    "--headless",
    ...input.command,
    "serve",
    "--cwd",
    input.cwd,
    "--log",
    win32.join(input.logDir, "host.log"),
  ]
    .map(windowsArgument)
    .join(" ");
}

/**
 * Per-user Windows Task Scheduler XML: starts Baya in a headless console at
 * user logon with no admin rights, stays alive on battery power with no time
 * limit, and automatically restarts on crash.
 */
export function buildWindowsTaskXml(
  input: Pick<StartupTarget, "command" | "cwd" | "logDir"> & { systemRoot: string },
): string {
  const conhost = win32.join(input.systemRoot, "System32", "conhost.exe");
  const args = [
    "--headless",
    ...input.command,
    "serve",
    "--cwd",
    input.cwd,
    "--log",
    win32.join(input.logDir, "host.log"),
  ]
    .map(windowsArgument)
    .join(" ");
  return `<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Baya host background service</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>true</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>${xml(conhost)}</Command>
      <Arguments>${xml(args)}</Arguments>
      <WorkingDirectory>${xml(input.cwd)}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
`;
}

/** One argument as CreateProcess's command-line parsing reads it back. */
export function windowsArgument(value: string): string {
  if (value !== "" && !/[\s"]/u.test(value)) return value;
  let quoted = '"';
  let slashes = 0;
  for (const char of value) {
    if (char === "\\") {
      slashes++;
      continue;
    }
    quoted += "\\".repeat(char === '"' ? slashes * 2 + 1 : slashes) + char;
    slashes = 0;
  }
  return `${quoted}${"\\".repeat(slashes * 2)}"`;
}

export function buildSystemdUnit(target: StartupTarget): string {
  const exec = [...target.command, "serve", "--cwd", target.cwd].map(systemdQuote).join(" ");
  return `[Unit]
Description=Baya host
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=${exec}
WorkingDirectory=${systemdQuote(target.cwd)}
Environment=${systemdQuote(`PATH=${target.path}`)}
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
`;
}

export function buildLaunchAgentPlist(target: StartupTarget): string {
  const args = [...target.command, "serve", "--cwd", target.cwd]
    .map((arg) => `    <string>${xml(arg)}</string>`)
    .join("\n");
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
${args}
  </array>
  <key>WorkingDirectory</key>
  <string>${xml(target.cwd)}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>${xml(target.path)}</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <dict>
    <key>SuccessfulExit</key>
    <false/>
  </dict>
  <key>StandardErrorPath</key>
  <string>${xml(join(target.logDir, "host.log"))}</string>
</dict>
</plist>
`;
}

function systemdUnitPath(): string {
  const config = process.env["XDG_CONFIG_HOME"] || join(homedir(), ".config");
  return join(config, "systemd", "user", SYSTEMD_UNIT);
}

function launchAgentPath(): string {
  return join(homedir(), "Library", "LaunchAgents", `${LAUNCHD_LABEL}.plist`);
}

function launchdDomain(): string {
  return `gui/${process.getuid?.() ?? 0}`;
}

function run(command: string, args: string[]): void {
  const result = spawnSync(command, args, { encoding: "utf8", windowsHide: true });
  if (result.error) throw new Error(`Could not run ${command}: ${result.error.message}`);
  if (result.status !== 0) {
    throw new Error((result.stderr || result.stdout || `${command} failed.`).trim());
  }
}

/** systemd double-quoted word; `%` is a specifier and must be doubled. */
function systemdQuote(value: string): string {
  return `"${value.replace(/[\\"]/g, "\\$&").replace(/%/g, "%%")}"`;
}

function xml(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}
