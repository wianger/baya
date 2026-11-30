import { describe, expect, test } from "vitest";
import {
  BAYA_RUN_KEY,
  BAYA_RUN_VALUE,
  BAYA_TASK_NAME,
  buildWindowsStartupCommand,
  buildWindowsTaskXml,
  windowsArgument,
} from "../src/service.ts";

describe("per-user Windows startup", () => {
  test("uses the current-user Task Scheduler name and legacy Run key", () => {
    expect(BAYA_TASK_NAME).toBe("BayaHost");
    expect(BAYA_RUN_KEY).toBe("HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    expect(BAYA_RUN_VALUE).toBe("BayaHost");
  });

  test("builds Task Scheduler XML with crash restart, battery resilience, and XML escaping", () => {
    const xml = buildWindowsTaskXml({
      command: ["C:\\Program Files\\baya.exe"],
      cwd: "C:\\Users\\A&B\\repo",
      logDir: "C:\\Users\\A&B\\.baya\\logs",
      systemRoot: "C:\\Windows",
    });
    expect(xml).toContain("<LogonTrigger>");
    expect(xml).toContain("<RunLevel>LeastPrivilege</RunLevel>");
    expect(xml).toContain("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>");
    expect(xml).toContain("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>");
    expect(xml).toContain("<RestartOnFailure>");
    expect(xml).toContain("<Command>C:\\Windows\\System32\\conhost.exe</Command>");
    expect(xml).toContain("<WorkingDirectory>C:\\Users\\A&amp;B\\repo</WorkingDirectory>");
    expect(xml).toContain("--headless &quot;C:\\Program Files\\baya.exe&quot; serve");
  });

  test("the Run key starts the host in a headless console, quoted for CreateProcess", () => {
    const command = buildWindowsStartupCommand({
      command: ["C:\\Program Files\\node.exe", "C:\\Users\\O'Brien\\baya\\dist\\cli.js"],
      cwd: "C:\\Users\\O'Brien\\project space\\",
      logDir: "C:\\Users\\O'Brien\\.baya\\logs",
      systemRoot: "C:\\Windows",
    });
    expect(command).toBe(
      'C:\\Windows\\System32\\conhost.exe --headless "C:\\Program Files\\node.exe" ' +
        "C:\\Users\\O'Brien\\baya\\dist\\cli.js serve --cwd " +
        "\"C:\\Users\\O'Brien\\project space\\\\\" --log C:\\Users\\O'Brien\\.baya\\logs\\host.log",
    );
  });

  test("arguments round-trip through Windows command-line parsing", () => {
    expect(windowsArgument("plain")).toBe("plain");
    expect(windowsArgument("")).toBe('""');
    expect(windowsArgument('say "hi"')).toBe('"say \\"hi\\""');
    expect(windowsArgument('a\\"b')).toBe('"a\\\\\\"b"');
    expect(windowsArgument("dir with space\\")).toBe('"dir with space\\\\"');
  });
});

const target = {
  command: ["/usr/bin/node", "/home/a b/baya/dist/cli.js"],
  cwd: '/home/a b/100% "done"',
  path: "/usr/local/bin:/usr/bin",
  logDir: "/home/a b/.baya/logs",
};

describe("systemd and launchd startup", () => {
  test("systemd unit quotes paths and escapes specifiers", async () => {
    const { buildSystemdUnit } = await import("../src/service.js");
    const unit = buildSystemdUnit(target);
    expect(unit).toContain(
      'ExecStart="/usr/bin/node" "/home/a b/baya/dist/cli.js" "serve" "--cwd" "/home/a b/100%% \\"done\\""',
    );
    expect(unit).toContain('Environment="PATH=/usr/local/bin:/usr/bin"');
    expect(unit).toContain("Restart=on-failure");
  });

  test("LaunchAgent plist escapes XML", async () => {
    const { buildLaunchAgentPlist } = await import("../src/service.js");
    const plist = buildLaunchAgentPlist({ ...target, cwd: "/Users/a&b/<repo>" });
    expect(plist).toContain("<string>/Users/a&amp;b/&lt;repo&gt;</string>");
    expect(plist).toContain("<key>RunAtLoad</key>");
  });
});
