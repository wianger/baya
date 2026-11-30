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
const MAX_IMAGE_CLIPBOARD_BYTES = 4 * 1024 * 1024;

function runWithBinaryInput(cmd: string, args: string[], input: Buffer): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = execFile(
      cmd,
      args,
      { timeout: TIMEOUT_MS, maxBuffer: MAX_IMAGE_CLIPBOARD_BYTES, windowsHide: true },
      (error) => (error ? reject(error) : resolve()),
    );
    child.stdin?.end(input);
  });
}

async function runBinaryOutput(cmd: string, args: string[]): Promise<Buffer> {
  const { stdout } = await exec(cmd, args, {
    timeout: TIMEOUT_MS,
    maxBuffer: MAX_IMAGE_CLIPBOARD_BYTES,
    windowsHide: true,
    encoding: "buffer",
  });
  return Buffer.isBuffer(stdout) ? stdout : Buffer.from(stdout);
}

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

/** Reads a PNG image from the computer's clipboard, if one is currently stored. */
export async function readClipboardImage(): Promise<{
  imageBase64: string;
  mimeType: "image/png";
} | null> {
  const label = hostLabel();
  if (label === "windows" || label === "wsl") {
    try {
      const b64 = (
        await runOutput("powershell.exe", [
          "-Sta",
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; " +
            "$img=[System.Windows.Forms.Clipboard]::GetImage(); " +
            "if($img -ne $null){ $ms=New-Object System.IO.MemoryStream; " +
            "$img.Save($ms,[System.Drawing.Imaging.ImageFormat]::Png); " +
            "[Convert]::ToBase64String($ms.ToArray()) }",
        ])
      ).trim();
      if (b64.length > 0 && b64.length <= MAX_IMAGE_CLIPBOARD_BYTES * 2) {
        return { imageBase64: b64, mimeType: "image/png" };
      }
      return null;
    } catch {
      if (label === "windows") return null;
    }
  }
  const candidates: [string, string[]][] =
    label === "macos"
      ? [["pngpaste", ["-"]]]
      : [
          ["wl-paste", ["--no-newline", "--type", "image/png"]],
          ["xclip", ["-o", "-selection", "clipboard", "-t", "image/png"]],
        ];
  for (const [cmd, args] of candidates) {
    try {
      const buf = await runBinaryOutput(cmd, args);
      if (buf.length > 8 && buf[0] === 0x89 && buf[1] === 0x50) {
        return { imageBase64: buf.toString("base64"), mimeType: "image/png" };
      }
    } catch {
      // Try next backend.
    }
  }
  return null;
}

/** Writes a base64-encoded PNG image onto the computer's clipboard. */
export async function writeClipboardImage(imageBase64: string): Promise<{ ok: true }> {
  const raw = Buffer.from(imageBase64.trim(), "base64");
  if (raw.length === 0 || raw.length > MAX_IMAGE_CLIPBOARD_BYTES) {
    throw RpcError.invalidParams("Clipboard image must be non-empty and under 4 MiB.");
  }
  const label = hostLabel();
  if (label === "windows" || label === "wsl") {
    try {
      await runWithInput(
        "powershell.exe",
        [
          "-Sta",
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; " +
            "$b64=[Console]::In.ReadToEnd().Trim(); " +
            "$bytes=[Convert]::FromBase64String($b64); " +
            "$ms=New-Object System.IO.MemoryStream(,$bytes); " +
            "$img=[System.Drawing.Image]::FromStream($ms); " +
            "[System.Windows.Forms.Clipboard]::SetImage($img)",
        ],
        raw.toString("base64"),
      );
      return { ok: true };
    } catch (error) {
      if (label === "windows") {
        throw new RpcError(
          -32000,
          `Could not write image clipboard: ${error instanceof Error ? error.message : String(error)}`,
        );
      }
    }
  }
  const candidates: [string, string[]][] = [
    ["wl-copy", ["--type", "image/png"]],
    ["xclip", ["-i", "-selection", "clipboard", "-t", "image/png"]],
  ];
  let lastError: unknown;
  for (const [cmd, args] of candidates) {
    try {
      await runWithBinaryInput(cmd, args, raw);
      return { ok: true };
    } catch (error) {
      lastError = error;
    }
  }
  throw new RpcError(
    -32000,
    `Could not write image clipboard on this computer: ${lastError instanceof Error ? lastError.message : "no image clipboard utility found"}`,
  );
}
