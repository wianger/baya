import { readdir } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import { findExecutable } from "../workspace/directories.ts";

/** Platform-tools' `adb`: on PATH, in an Android SDK, or a Scoop app. */
export async function findAdb(env: NodeJS.ProcessEnv = process.env): Promise<string | null> {
  const onPath = await findExecutable("adb");
  if (onPath) return onPath;
  const exe = process.platform === "win32" || env["WSL_DISTRO_NAME"] ? ".exe" : "";
  const sdks = [
    env["ANDROID_HOME"],
    env["ANDROID_SDK_ROOT"],
    process.platform === "win32" && env["LOCALAPPDATA"]
      ? join(env["LOCALAPPDATA"], "Android", "Sdk")
      : undefined,
    process.platform === "darwin" ? join(homedir(), "Library", "Android", "sdk") : undefined,
    join(homedir(), "Android", "Sdk"),
  ].filter((dir): dir is string => Boolean(dir));
  const scoops = [
    env["SCOOP"],
    env["SCOOP_GLOBAL"],
    join(homedir(), "scoop"),
    "C:\\Scoop",
    "/mnt/c/Scoop",
  ]
    .filter((dir): dir is string => Boolean(dir))
    .map((dir) => join(dir, "apps"));
  for (const apps of scoops) {
    try {
      for (const app of await readdir(apps)) {
        sdks.push(join(apps, app, "current"));
      }
    } catch {
      // No Scoop there.
    }
  }
  for (const sdk of sdks) {
    for (const candidate of [join(sdk, "platform-tools", `adb${exe}`), join(sdk, `adb${exe}`)]) {
      const found = await findExecutable(candidate);
      if (found) return found;
    }
  }
  return null;
}
