/**
 * Reviewing an agent's work from the phone: what changed in the session's
 * repository, each file's diff in hunks, reverting a hunk or a file, and
 * committing, pushing and opening a pull request.
 */
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import { rm } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, isAbsolute, join, relative, resolve, sep } from "node:path";
import { promisify } from "node:util";
import { RpcError } from "../acp/jsonrpc.ts";

function worktreesBase(): string {
  const bayaHome = process.env["BAYA_HOME"]?.trim() || join(homedir(), ".baya");
  return join(bayaHome, "worktrees");
}

const run = promisify(execFile);
const MAX_BUFFER = 32 * 1024 * 1024;

type Json = Record<string, unknown>;

async function git(cwd: string, args: string[], input?: string): Promise<string> {
  try {
    if (input !== undefined) {
      return await new Promise((done, fail) => {
        const child = execFile(
          "git",
          args,
          { cwd, maxBuffer: MAX_BUFFER, windowsHide: true },
          (error, stdout, stderr) =>
            error ? fail(Object.assign(error, { stderr })) : done(stdout),
        );
        child.stdin?.end(input);
      });
    }
    const { stdout } = await run("git", args, { cwd, maxBuffer: MAX_BUFFER, windowsHide: true });
    return stdout;
  } catch (error) {
    const stderr = String((error as { stderr?: unknown }).stderr ?? "").trim();
    throw new RpcError(-32000, stderr || (error as Error).message);
  }
}

async function root(cwd: string): Promise<string> {
  try {
    return (
      await run("git", ["rev-parse", "--show-toplevel"], { cwd, windowsHide: true })
    ).stdout.trim();
  } catch {
    throw new RpcError(-32000, "This folder is not in a git repository.", { reason: "not_git" });
  }
}

/** [path] relative to the repository, refusing anything outside it. */
function inside(repo: string, path: string): string {
  const rel = relative(repo, isAbsolute(path) ? path : resolve(repo, path));
  if (!rel || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) {
    throw RpcError.invalidParams("That file is not in this repository.");
  }
  return rel.split("\\").join("/");
}

interface DiffLine {
  kind: "+" | "-" | " ";
  text: string;
  /** Pre-computed intra-line changed `[start, end)` character spans. */
  spans?: [number, number][];
}

interface DiffHunk {
  header: string;
  oldStart: number;
  newStart: number;
  lines: DiffLine[];
}

/**
 * Computes common-prefix / common-suffix changed spans between an adjacent
 * removed and added line so mobile clients render word-level diff highlights
 * with zero client-side diff cost.
 */
function annotatePairedSpans(lines: DiffLine[]): void {
  let i = 0;
  while (i < lines.length) {
    if (lines[i]!.kind !== "-") {
      i++;
      continue;
    }
    const delStart = i;
    while (i < lines.length && lines[i]!.kind === "-") i++;
    const addStart = i;
    while (i < lines.length && lines[i]!.kind === "+") i++;
    const pairs = Math.min(addStart - delStart, i - addStart);
    for (let k = 0; k < pairs; k++) {
      const a = lines[delStart + k]!.text;
      const b = lines[addStart + k]!.text;
      if (!a || !b || a === b) continue;
      let prefix = 0;
      const maxPrefix = Math.min(a.length, b.length);
      while (prefix < maxPrefix && a[prefix] === b[prefix]) prefix++;
      let suffix = 0;
      const maxSuffix = Math.min(a.length - prefix, b.length - prefix);
      while (suffix < maxSuffix && a[a.length - 1 - suffix] === b[b.length - 1 - suffix]) {
        suffix++;
      }
      const aEnd = a.length - suffix;
      const bEnd = b.length - suffix;
      if (aEnd > prefix && aEnd - prefix < a.length) {
        lines[delStart + k]!.spans = [[prefix, aEnd]];
      }
      if (bEnd > prefix && bEnd - prefix < b.length) {
        lines[addStart + k]!.spans = [[prefix, bEnd]];
      }
    }
  }
}

/** Hunks of one file's unified diff; the file headers are left out. */
export function parseHunks(patch: string): DiffHunk[] {
  const hunks: DiffHunk[] = [];
  for (const line of patch.split("\n")) {
    const header = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/u.exec(line);
    if (header) {
      hunks.push({
        header: line,
        oldStart: Number(header[1]),
        newStart: Number(header[2]),
        lines: [],
      });
      continue;
    }
    const hunk = hunks.at(-1);
    if (!hunk || line.startsWith("\\")) continue;
    const kind = line[0];
    if (kind === "+" || kind === "-" || kind === " ") {
      hunk.lines.push({ kind, text: line.slice(1) });
    }
  }
  for (const hunk of hunks) annotatePairedSpans(hunk.lines);
  return hunks;
}

/** The file headers of a unified diff, up to its first hunk. */
function fileHeader(patch: string): string {
  const at = patch.indexOf("\n@@");
  return at === -1 ? patch : patch.slice(0, at + 1);
}

async function filePatch(repo: string, path: string, untracked: boolean): Promise<string> {
  if (!untracked) return git(repo, ["diff", "--no-color", "--no-ext-diff", "HEAD", "--", path]);
  // An untracked file: its whole content, as added.
  try {
    await run("git", ["diff", "--no-color", "--no-index", "--", "/dev/null", path], {
      cwd: repo,
      maxBuffer: MAX_BUFFER,
      windowsHide: true,
    });
    return "";
  } catch (error) {
    // --no-index exits 1 when the files differ, which is the point.
    return String((error as { stdout?: unknown }).stdout ?? "");
  }
}

async function untrackedFiles(repo: string): Promise<Set<string>> {
  const out = await git(repo, ["ls-files", "--others", "--exclude-standard", "-z"]);
  return new Set(out.split("\0").filter(Boolean));
}

export async function gitStatus(cwd: string): Promise<Json> {
  const repo = await root(cwd);
  const branchLines = (await git(repo, ["status", "--porcelain=v2", "--branch", "-z"]))
    .split("\0")
    .filter((line) => line.startsWith("# "));
  const value = (key: string) =>
    branchLines.find((line) => line.startsWith(`# ${key} `))?.slice(key.length + 3);
  const [ahead, behind] = (value("branch.ab") ?? "+0 -0")
    .split(" ")
    .map((n) => Math.abs(Number(n)));
  const counts = new Map<string, [number, number]>();
  for (const line of (await git(repo, ["diff", "--numstat", "HEAD"]).catch(() => "")).split("\n")) {
    const [added, removed, path] = line.split("\t");
    if (path) counts.set(path, [Number(added) || 0, Number(removed) || 0]);
  }
  const stagedSet = new Set(
    (await git(repo, ["diff", "--cached", "--name-only"]).catch(() => ""))
      .split(/\r?\n/u)
      .map((s) => s.trim())
      .filter(Boolean),
  );
  const files: Json[] = [];
  const names = await git(repo, ["diff", "--name-status", "HEAD"]).catch(() => "");
  for (const line of names.split("\n")) {
    const [status, ...rest] = line.split("\t");
    const path = rest.at(-1);
    if (!status || !path) continue;
    const [added, removed] = counts.get(path) ?? [0, 0];
    files.push({ path, status: status[0], added, removed, staged: stagedSet.has(path) });
  }
  for (const path of await untrackedFiles(repo)) {
    files.push({ path, status: "?", added: 0, removed: 0, staged: false });
  }
  return {
    root: repo,
    branch: value("branch.head") ?? "HEAD",
    upstream: value("branch.upstream") ?? null,
    ahead: ahead ?? 0,
    behind: behind ?? 0,
    files,
  };
}

export async function gitDiff(cwd: string, path: string): Promise<Json> {
  const repo = await root(cwd);
  const file = inside(repo, path);
  const untracked = (await untrackedFiles(repo)).has(file);
  return { path: file, untracked, hunks: parseHunks(await filePatch(repo, file, untracked)) };
}

/** Undoes one hunk of [path] in the working tree. */
export async function gitRevertHunk(cwd: string, path: string, index: number): Promise<Json> {
  const repo = await root(cwd);
  const file = inside(repo, path);
  if ((await untrackedFiles(repo)).has(file)) return gitRevertFile(cwd, path);
  const patch = await filePatch(repo, file, false);
  const hunks = patch.split(/\n(?=@@ )/u).slice(1);
  const hunk = hunks[index];
  if (hunk === undefined) throw RpcError.invalidParams("That change is no longer there.");
  const single = `${fileHeader(patch)}${hunk.endsWith("\n") ? hunk : `${hunk}\n`}`;
  await git(repo, ["apply", "--reverse", "--recount", "-"], single);
  return gitDiff(cwd, path);
}

/** Puts [path] back as it is in HEAD; a file new since then is deleted. */
export async function gitRevertFile(cwd: string, path: string): Promise<Json> {
  const repo = await root(cwd);
  const file = inside(repo, path);
  if ((await untrackedFiles(repo)).has(file)) {
    await rm(join(repo, file), { force: true });
  } else {
    await git(repo, ["restore", "--source=HEAD", "--staged", "--worktree", "--", file]);
  }
  return {};
}

export async function gitCommit(cwd: string, message: string): Promise<Json> {
  const repo = await root(cwd);
  if (!message.trim()) throw RpcError.invalidParams("A commit needs a message.");
  await git(repo, ["add", "--all"]);
  await git(repo, ["commit", "--quiet", "-m", message]);
  const sha = (await git(repo, ["rev-parse", "--short", "HEAD"])).trim();
  return { commit: sha };
}

export async function gitPush(cwd: string): Promise<Json> {
  const repo = await root(cwd);
  const status = await gitStatus(cwd);
  await git(
    repo,
    status["upstream"]
      ? ["push", "--quiet"]
      : ["push", "--quiet", "--set-upstream", "origin", "HEAD"],
  );
  return {};
}

/** Opens a pull request for the current branch with the GitHub CLI. */
export async function openPullRequest(cwd: string, title: string, body: string): Promise<Json> {
  const repo = await root(cwd);
  try {
    const { stdout } = await run("gh", ["pr", "create", "--title", title, "--body", body || " "], {
      cwd: repo,
      windowsHide: true,
    });
    return { url: stdout.trim().split("\n").at(-1) ?? "" };
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === "ENOENT") {
      throw new RpcError(
        -32000,
        "Opening a pull request needs the GitHub CLI (gh) on this computer.",
      );
    }
    const stderr = String((error as { stderr?: unknown }).stderr ?? "").trim();
    throw new RpcError(-32000, stderr || (error as Error).message);
  }
}

/** A name safe for a branch and a folder. */
function worktreeSlug(name: string): string {
  return (
    name
      .toLowerCase()
      .replace(/[^a-z0-9]+/gu, "-")
      .replace(/^-+|-+$/gu, "")
      .slice(0, 32) || "agent"
  );
}

/**
 * A new worktree of [cwd]'s repository on its own branch, from HEAD, so
 * agents working side by side never edit the same files. It lives under
 * `~/.baya/worktrees`, outside the repository; the result names the folder
 * matching [cwd] inside it.
 */
export async function createWorktree(cwd: string, name: string): Promise<Json> {
  const repo = await root(cwd);
  const id = createHash("sha256").update(repo).digest("hex").slice(0, 8);
  const parent = join(worktreesBase(), `${worktreeSlug(basename(repo))}-${id}`);
  const stamp = new Date().toISOString().slice(0, 16).replace(/[-:T]/gu, "");
  let slug = `${worktreeSlug(name)}-${stamp}`;
  for (let n = 2; existsSync(join(parent, slug)); n++) slug = `${worktreeSlug(name)}-${stamp}-${n}`;
  const path = join(parent, slug);
  const branch = `baya/${slug}`;
  await git(repo, ["worktree", "add", "--quiet", "-b", branch, path, "HEAD"]);
  return { root: path, path: join(path, relative(repo, resolve(cwd))), branch };
}

/** Removes a worktree [createWorktree] made, and its branch. */
export async function removeWorktree(path: string): Promise<Json> {
  const worktree = realpathSync(await root(path));
  const baseRaw = worktreesBase();
  const base = existsSync(baseRaw) ? realpathSync(baseRaw) : baseRaw;
  const rel = relative(base, worktree);
  if (!rel || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) {
    throw RpcError.invalidParams("Baya removes only the worktrees it made.");
  }
  const branch = (await git(worktree, ["branch", "--show-current"])).trim();
  const common = (
    await git(worktree, ["rev-parse", "--path-format=absolute", "--git-common-dir"])
  ).trim();
  await git(worktree, ["worktree", "remove", "--force", worktree]);
  if (branch.startsWith("baya/")) {
    await git(resolve(common, ".."), ["branch", "-D", branch]).catch(() => "");
  }
  return {};
}

export interface WorktreeEntry {
  path: string;
  head: string;
  branch: string | null;
  detached: boolean;
  bare: boolean;
  current: boolean;
  managed: boolean;
}

/** Lists every git worktree of [cwd]'s repository, marking current & Baya-managed ones. */
export async function listWorktrees(cwd: string): Promise<{ worktrees: WorktreeEntry[] }> {
  const repo = realpathSync(await root(cwd));
  const baseRaw = worktreesBase();
  const base = existsSync(baseRaw) ? realpathSync(baseRaw) : baseRaw;
  const raw = await git(repo, ["worktree", "list", "--porcelain"]);
  const entries: WorktreeEntry[] = [];

  for (const block of raw.trim().split(/\r?\n\r?\n/u)) {
    if (!block.trim()) continue;
    let path = "";
    let head = "";
    let branch: string | null = null;
    let detached = false;
    let bare = false;
    for (const line of block.split(/\r?\n/u)) {
      if (line.startsWith("worktree ")) {
        path = line.slice("worktree ".length).trim();
      } else if (line.startsWith("HEAD ")) {
        head = line.slice("HEAD ".length).trim().slice(0, 8);
      } else if (line.startsWith("branch ")) {
        branch = line
          .slice("branch ".length)
          .trim()
          .replace(/^refs\/heads\//u, "");
      } else if (line === "detached") {
        detached = true;
      } else if (line === "bare") {
        bare = true;
      }
    }
    if (!path) continue;
    const canonical = existsSync(path) ? realpathSync(path) : path;
    const relToBase = relative(base, canonical);
    const managed =
      Boolean(relToBase) &&
      relToBase !== ".." &&
      !relToBase.startsWith(`..${sep}`) &&
      !isAbsolute(relToBase);
    entries.push({
      path: canonical,
      head,
      branch,
      detached,
      bare,
      current: canonical === repo,
      managed,
    });
  }
  return { worktrees: entries };
}

export interface BranchEntry {
  name: string;
  current: boolean;
  upstream?: string;
}

/** Lists local branches of [cwd]'s repository. */
export async function gitBranches(
  cwd: string,
): Promise<{ current: string; branches: BranchEntry[] }> {
  const repo = await root(cwd);
  const raw = await git(repo, [
    "for-each-ref",
    "--sort=-committerdate",
    "--format=%(HEAD)\t%(refname:short)\t%(upstream:short)",
    "refs/heads",
  ]);
  const branches: BranchEntry[] = [];
  let current = "";
  for (const line of raw.split(/\r?\n/u)) {
    if (!line.trim()) continue;
    const [head, name = "", upstream = ""] = line.split("\t");
    if (!name) continue;
    const isCurrent = head === "*";
    if (isCurrent) current = name;
    branches.push({
      name,
      current: isCurrent,
      ...(upstream ? { upstream } : {}),
    });
  }
  return { current, branches };
}

/** Switches to [branch], or creates and checks it out when [create] is true. */
export async function gitCheckout(
  cwd: string,
  branch: string,
  create = false,
): Promise<{ branch: string }> {
  const clean = branch.trim();
  if (!clean || clean.startsWith("-") || /\s/u.test(clean) || clean.includes("..")) {
    throw RpcError.invalidParams("Invalid branch name.");
  }
  const repo = await root(cwd);
  await git(repo, create ? ["checkout", "-b", clean] : ["checkout", clean]);
  return { branch: clean };
}

export interface StashEntry {
  ref: string;
  message: string;
}

/** Lists, pushes, or pops git stashes in [cwd]'s repository. */
export async function gitStash(
  cwd: string,
  action: "list" | "push" | "pop",
  message?: string,
): Promise<{ ok: boolean; stashes?: StashEntry[] }> {
  const repo = await root(cwd);
  if (action === "list") {
    const raw = await git(repo, ["stash", "list", "--format=%gd\t%s"]);
    const stashes: StashEntry[] = [];
    for (const line of raw.split(/\r?\n/u)) {
      if (!line.trim()) continue;
      const [ref = "", ...rest] = line.split("\t");
      if (ref) stashes.push({ ref, message: rest.join("\t") });
    }
    return { ok: true, stashes };
  }
  if (action === "push") {
    const args = ["stash", "push", "--include-untracked"];
    if (message?.trim()) args.push("-m", message.trim());
    await git(repo, args);
    return { ok: true };
  }
  if (action === "pop") {
    await git(repo, ["stash", "pop"]);
    return { ok: true };
  }
  throw RpcError.invalidParams("action must be 'list', 'push', or 'pop'.");
}

export interface CommitEntry {
  hash: string;
  subject: string;
  author: string;
  relative: string;
}

/** Returns the most recent commits of [cwd]'s repository. */
export async function gitLog(cwd: string, limit = 20): Promise<{ commits: CommitEntry[] }> {
  const repo = await root(cwd);
  const clamped = Math.max(1, Math.min(50, Math.floor(limit)));
  const raw = await git(repo, ["log", "-n", String(clamped), "--format=%h\t%s\t%an\t%ar"]).catch(
    () => "",
  );
  const commits: CommitEntry[] = [];
  for (const line of raw.split(/\r?\n/u)) {
    if (!line.trim()) continue;
    const [hash = "", subject = "", author = "", relativeTime = ""] = line.split("\t");
    if (hash) commits.push({ hash, subject, author, relative: relativeTime });
  }
  return { commits };
}

/** Fetches remote tracking refs (`git fetch --prune`). */
export async function gitFetch(cwd: string): Promise<{ ok: true; output: string }> {
  const repo = await root(cwd);
  const output = (await git(repo, ["fetch", "--prune"])).trim();
  return { ok: true, output };
}

/** Fast-forward pulls the current branch (`git pull --ff-only`). */
export async function gitPull(cwd: string): Promise<{ ok: true; output: string }> {
  const repo = await root(cwd);
  const output = (await git(repo, ["pull", "--ff-only"])).trim();
  return { ok: true, output };
}

/** Stages [paths] (or all changes if empty) and returns refreshed git status. */
export async function gitStage(cwd: string, paths?: string[]): Promise<Json> {
  const repo = await root(cwd);
  const clean = (paths ?? []).map((p) => p.trim()).filter(Boolean);
  if (clean.length === 0) {
    await git(repo, ["add", "-A"]);
  } else {
    for (const p of clean) inside(repo, p);
    await git(repo, ["add", "--", ...clean]);
  }
  return gitStatus(repo);
}

/** Unstages [paths] (or all staged changes if empty) and returns refreshed git status. */
export async function gitUnstage(cwd: string, paths?: string[]): Promise<Json> {
  const repo = await root(cwd);
  const clean = (paths ?? []).map((p) => p.trim()).filter(Boolean);
  if (clean.length === 0) {
    await git(repo, ["reset", "HEAD"]);
  } else {
    for (const p of clean) inside(repo, p);
    await git(repo, ["reset", "HEAD", "--", ...clean]);
  }
  return gitStatus(repo);
}

/** Returns metadata and unified diff for a specific commit [hash]. */
export async function gitCommitDiff(
  cwd: string,
  hash: string,
): Promise<{
  hash: string;
  subject: string;
  author: string;
  relative: string;
  stat: string;
  diff: string;
  truncated: boolean;
}> {
  const clean = hash.trim();
  if (!/^[0-9a-f]{4,40}$/iu.test(clean)) {
    throw RpcError.invalidParams("Invalid commit hash.");
  }
  const repo = await root(cwd);
  const metaRaw = await git(repo, ["show", "-s", "--format=%h\t%s\t%an\t%ar", clean]);
  const [shortHash = clean, subject = "", author = "", relativeTime = ""] = metaRaw
    .trim()
    .split("\t");
  const stat = (await git(repo, ["show", "--stat", "--format=", clean])).trim();
  const fullDiff = await git(repo, ["show", "--patch", "--format=", "--no-color", clean]);
  const maxChars = 128 * 1024;
  const truncated = fullDiff.length > maxChars;
  return {
    hash: shortHash,
    subject,
    author,
    relative: relativeTime,
    stat,
    diff: truncated ? fullDiff.slice(0, maxChars) : fullDiff,
    truncated,
  };
}
