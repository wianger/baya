/**
 * The phone as an Android device for the computer's agents: Baya pairs and
 * connects the computer's `adb` with the phone's Wireless debugging over
 * the tailnet, after which any agent can run `adb` against it.
 */
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { RpcError } from "../acp/jsonrpc.ts";
import { findAdb } from "./adb_path.ts";
import {
  connectedPhone,
  installPhoneTools,
  phoneToolsReady,
  rememberPhone,
} from "./phone_tools.ts";

export { findAdb };

const run = promisify(execFile);
const ADDRESS = /^(?:[0-9A-Za-z][0-9A-Za-z.-]*|\[[0-9A-Fa-f:]+\]):(\d{1,5})$/u;

async function adb(...args: string[]): Promise<string> {
  const path = await findAdb();
  if (!path) {
    throw new RpcError(-32000, "This computer has no adb. Install Android platform-tools.", {
      reason: "no_adb",
    });
  }
  try {
    const { stdout, stderr } = await run(path, args, { timeout: 30_000, windowsHide: true });
    return `${stdout}${stderr}`.trim();
  } catch (error) {
    const output = error as { stdout?: string; stderr?: string; message: string };
    throw new Error(`${output.stdout ?? ""}${output.stderr ?? ""}`.trim() || output.message);
  }
}

function address(value: unknown): string {
  const match = typeof value === "string" ? ADDRESS.exec(value) : null;
  const port = match ? Number(match[1]) : 0;
  if (!match || port < 1 || port > 65535) {
    throw RpcError.invalidParams("An address is ip:port.");
  }
  return value as string;
}

interface AdbDevice {
  serial: string;
  state: string;
}

/** `adb devices`: what the computer's adb sees, and whether there is one. */
export async function adbStatus(): Promise<{
  adb: string | null;
  devices: AdbDevice[];
  tools: boolean;
}> {
  const path = await findAdb();
  if (!path) return { adb: null, devices: [], tools: phoneToolsReady() };
  const listed = await adb("devices");
  const devices = listed
    .split(/\r?\n/u)
    .slice(1)
    .map((line) => line.trim().split(/\s+/u))
    .filter((parts) => parts.length >= 2 && parts[0])
    .map(([serial, state]) => ({ serial: serial!, state: state! }));
  return { adb: path, devices, tools: phoneToolsReady() };
}

/** `adb pair <address> <code>`, the six digits Wireless debugging shows. */
export async function adbPair(target: unknown, code: unknown): Promise<{ output: string }> {
  if (typeof code !== "string" || !/^\d{6}$/u.test(code)) {
    throw RpcError.invalidParams("The pairing code is six digits.");
  }
  const output = await adb("pair", address(target), code);
  if (!/Successfully paired/iu.test(output)) throw new Error(output || "Pairing failed.");
  return { output };
}

/** `adb connect <address>`; the device must then show as `device`. */
export async function adbConnect(target: unknown): Promise<{ serial: string; output: string }> {
  const serial = address(target);
  const output = await adb("connect", serial);
  if (!/connected to/iu.test(output) || /failed|unable|cannot/iu.test(output)) {
    throw new Error(output || "Could not connect.");
  }
  const { devices } = await adbStatus();
  const state = devices.find((device) => device.serial === serial)?.state;
  if (state !== "device") {
    throw new Error(
      state === "unauthorized"
        ? "The phone has not allowed this computer yet. Pair it first."
        : `The phone is ${state ?? "not listed"}.`,
    );
  }
  // Sessions started from now on get the phone as MCP tools.
  rememberPhone(serial);
  void installPhoneTools();
  return { serial, output };
}

export async function adbDisconnect(target: unknown): Promise<{ output: string }> {
  const serial = address(target);
  const output = await adb("disconnect", serial);
  if (connectedPhone() === serial) rememberPhone(null);
  return { output };
}
