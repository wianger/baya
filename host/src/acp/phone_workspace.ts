/**
 * Workspace, file, archive, git, worktree, ADB, and remote-screen `_baya/*`
 * JSON-RPC handlers delegated from PhoneConnection.
 */
import { readDesktopTerminalTheme } from "../herdr/theme.ts";
import { adbConnect, adbDisconnect, adbPair, adbStatus } from "../integrations/adb.ts";
import { installSunshine, sunshinePin, sunshineState } from "../screen/sunshine.ts";
import { tailnetSelf } from "../tailnet/pairing_server.ts";
import { readClipboard, writeClipboard } from "../workspace/clipboard.ts";
import { browseDirectory, resolveDirectory } from "../workspace/directories.ts";
import { convertToPdf, extractEntry, listArchive } from "../workspace/file_views.ts";
import {
  createWorktree,
  gitCommit,
  gitDiff,
  gitPush,
  gitRevertFile,
  gitRevertHunk,
  gitStatus,
  listWorktrees,
  openPullRequest,
  removeWorktree,
} from "../workspace/git.ts";
import { previewProxies } from "../workspace/preview_proxy.ts";
import { browseSessionFiles, readSessionFile } from "../workspace/session_files.ts";
import { type Json, RpcError } from "./jsonrpc.ts";

export const UNHANDLED = Symbol("unhandled");

export function stringParam(params: Json, name: string): string {
  const value = params[name];
  if (typeof value !== "string" || !value) throw RpcError.invalidParams(`${name} is required.`);
  return value;
}

export function numberParam(params: Json, name: string): number {
  const value = params[name];
  if (typeof value !== "number") throw RpcError.invalidParams(`${name} is required.`);
  return value;
}

export function optionalNumber(params: Json, name: string): number | undefined {
  const value = params[name];
  return typeof value === "number" ? value : undefined;
}

export function optionalString(params: Json, name: string): string | undefined {
  const value = params[name];
  return typeof value === "string" && value ? value : undefined;
}

/**
 * Handles workspace, git, archive, ADB and remote-screen `_baya/*` methods.
 * Returns [UNHANDLED] when [method] belongs to the core session/terminal router.
 */
export async function handleWorkspaceMethod(
  method: string,
  params: Json,
  sessionCwd: () => string,
): Promise<unknown> {
  switch (method) {
    case "_baya/browse":
      return browseDirectory(optionalString(params, "path"), params["showHidden"] === true);
    case "_baya/files":
      return browseSessionFiles(
        sessionCwd(),
        optionalString(params, "path"),
        params["showHidden"] === true,
      );
    case "_baya/read_file":
      return readSessionFile(sessionCwd(), stringParam(params, "path"));
    case "_baya/archive_list":
      return listArchive(sessionCwd(), stringParam(params, "path"));
    case "_baya/archive_extract":
      return extractEntry(sessionCwd(), stringParam(params, "path"), stringParam(params, "entry"));
    case "_baya/convert_pdf":
      return convertToPdf(sessionCwd(), stringParam(params, "path"));
    case "_baya/adb_status":
      return adbStatus();
    case "_baya/adb_pair":
      return adbPair(params["address"], params["code"]);
    case "_baya/adb_connect":
      return adbConnect(params["address"]);
    case "_baya/adb_disconnect":
      return adbDisconnect(params["address"]);
    case "_baya/git_status":
      return gitStatus(sessionCwd());
    case "_baya/git_diff":
      return gitDiff(sessionCwd(), stringParam(params, "path"));
    case "_baya/git_revert": {
      const cwd = sessionCwd();
      const path = stringParam(params, "path");
      const hunk = params["hunk"];
      return typeof hunk === "number" ? gitRevertHunk(cwd, path, hunk) : gitRevertFile(cwd, path);
    }
    case "_baya/git_commit":
      return gitCommit(sessionCwd(), stringParam(params, "message"));
    case "_baya/git_push":
      return gitPush(sessionCwd());
    case "_baya/pr_create":
      return openPullRequest(
        sessionCwd(),
        stringParam(params, "title"),
        optionalString(params, "body") ?? "",
      );
    case "_baya/worktree_list": {
      const target = optionalString(params, "cwd");
      return listWorktrees(target ? await resolveDirectory(target) : sessionCwd());
    }
    case "_baya/worktree_create": {
      const target = optionalString(params, "cwd");
      return createWorktree(
        target ? await resolveDirectory(target) : sessionCwd(),
        stringParam(params, "name"),
      );
    }
    case "_baya/worktree_remove":
      return removeWorktree(stringParam(params, "path"));
    case "_baya/clipboard_get":
      return readClipboard();
    case "_baya/clipboard_set": {
      const text = params["text"];
      if (typeof text !== "string") throw RpcError.invalidParams("text is required.");
      return writeClipboard(text);
    }
    case "_baya/terminal_theme":
      return { theme: readDesktopTerminalTheme() };
    case "_baya/preview_open":
      return previewProxies.open(numberParam(params, "port"));
    case "_baya/preview_close":
      return { closed: await previewProxies.close(numberParam(params, "port")) };
    case "_baya/preview_list":
      return { previews: previewProxies.list() };
    case "_baya/screen_info": {
      // Where the phone's Moonlight core reaches Sunshine: this computer's
      // tailnet name, and whether Sunshine is ready to stream.
      const [state, self] = await Promise.all([sunshineState(), tailnetSelf()]);
      return { ...state, address: self?.dnsName ?? null };
    }
    case "_baya/screen_install":
      // Remote control asked for and Sunshine not here yet: put it in.
      return installSunshine();
    case "_baya/screen_pair":
      await sunshinePin(stringParam(params, "pin"), optionalString(params, "name") ?? "Baya");
      return {};
    default:
      return UNHANDLED;
  }
}
