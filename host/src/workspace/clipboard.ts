/**
 * Cross-platform desktop clipboard access for Baya's encrypted control channel
 * (Windows, WSL, macOS, Wayland, and X11).
 */
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { RpcError } from "../acp/jsonrpc.ts";
import { hostLabel } from "../tailnet/pairing_server.ts";

const exec = promisify(execFile);
const TIMEOUT_MS = 5_000;
const MAX_CLIPBOARD_BYTES = 1024 * 1024;

function runWithInput(cmd: string, args: string[], input: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = execFile(
      cmd,
      args,
      { timeout: TIMEOUT_MS, maxBuffer: MAX_CLIPBOARD_BYTES, windowsHide: true },
      (error) => (error ? reject(error) : resolve()),
    );
    child.stdin?.end(input, "utf8");
  });
}

async function runOutput(cmd: string, args: string[]): Promise<string> {
  const { stdout } = await exec(cmd, args, {
    timeout: TIMEOUT_MS,
    maxBuffer: MAX_CLIPBOARD_BYTES,
    windowsHide: true,
    encoding: "utf8",
  });
  return stdout;
}

/** Reads plain text from the computer's clipboard. */
export async function readClipboard(): Promise<{ text: string }> {
  const label = hostLabel();
  const candidates: [string, string[]][] =
    label === "windows"
      ? [
          [
            "powershell.exe",
            [
              "-NoProfile",
              "-NonInteractive",
              "-Command",
              "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-Clipboard -Raw",
            ],
          ],
        ]
      : label === "wsl"
        ? [
            [
              "powershell.exe",
              [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-Clipboard -Raw",
              ],
            ],
            ["wl-paste", ["--no-newline"]],
            ["xclip", ["-o", "-selection", "clipboard"]],
          ]
        : label === "macos"
          ? [["pbpaste", []]]
          : [
              ["wl-paste", ["--no-newline"]],
              ["xclip", ["-o", "-selection", "clipboard"]],
              ["xsel", ["--clipboard", "--output"]],
            ];

  let lastError: unknown;
  for (const [cmd, args] of candidates) {
    try {
      const raw = await runOutput(cmd, args);
      // Trim Windows PowerShell's trailing CRLF if present.
      const text =
        label === "windows" || cmd === "powershell.exe"
          ? raw.replace(/\r\n$/u, "").replace(/\r\n/gu, "\n")
          : raw;
      return { text };
    } catch (error) {
      lastError = error;
    }
  }
  throw new RpcError(
    -32000,
    `Could not read clipboard on this computer: ${lastError instanceof Error ? lastError.message : "no clipboard utility found"}`,
  );
}

/** Writes plain text to the computer's clipboard. */
export async function writeClipboard(text: string): Promise<{ ok: true }> {
  if (Buffer.byteLength(text, "utf8") > MAX_CLIPBOARD_BYTES) {
    throw RpcError.invalidParams("Clipboard payload exceeds 1 MiB.");
  }
  const label = hostLabel();
  const candidates: [string, string[]][] =
    label === "windows"
      ? [
          [
            "powershell.exe",
            [
              "-NoProfile",
              "-NonInteractive",
              "-Command",
              "[Console]::InputEncoding=[System.Text.Encoding]::UTF8; Set-Clipboard -Value ([Console]::In.ReadToEnd())",
            ],
          ],
        ]
      : label === "wsl"
        ? [
            [
              "powershell.exe",
              [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::InputEncoding=[System.Text.Encoding]::UTF8; Set-Clipboard -Value ([Console]::In.ReadToEnd())",
              ],
            ],
            ["wl-copy", []],
            ["xclip", ["-i", "-selection", "clipboard"]],
          ]
        : label === "macos"
          ? [["pbcopy", []]]
          : [
              ["wl-copy", []],
              ["xclip", ["-i", "-selection", "clipboard"]],
              ["xsel", ["--clipboard", "--input"]],
            ];

  let lastError: unknown;
  for (const [cmd, args] of candidates) {
    try {
      await runWithInput(cmd, args, text);
      return { ok: true };
    } catch (error) {
      lastError = error;
    }
  }
  throw new RpcError(
    -32000,
    `Could not write clipboard on this computer: ${lastError instanceof Error ? lastError.message : "no clipboard utility found"}`,
  );
}
