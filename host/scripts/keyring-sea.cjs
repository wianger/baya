// Stands in for @napi-rs/keyring inside the single executable: the native
// addon travels as an embedded asset and is loaded from a verified copy in
// this user's private Baya cache directory (never a shared temp directory).
const { createHash, randomBytes } = require("node:crypto");
const {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} = require("node:fs");
const { homedir } = require("node:os");
const { join } = require("node:path");
const sea = require("node:sea");

const asset = Buffer.from(sea.getRawAsset("keyring.node"));
const digest = createHash("sha256").update(asset).digest("hex");
const base = process.env.BAYA_HOME?.trim() || join(homedir(), ".baya");
const dir = join(base, "cache");
const file = join(
  dir,
  `keyring-${__BAYA_VERSION__}-${process.platform}-${process.arch}-${digest.slice(0, 12)}.node`,
);

function isVerified(path) {
  try {
    if (!existsSync(path) || !lstatSync(path).isFile()) return false;
    return createHash("sha256").update(readFileSync(path)).digest("hex") === digest;
  } catch {
    return false;
  }
}

if (!isVerified(file)) {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  try {
    chmodSync(dir, 0o700);
  } catch {
    // Windows ignores POSIX modes.
  }
  const tmp = join(dir, `.keyring-${process.pid}-${randomBytes(8).toString("hex")}.tmp`);
  try {
    writeFileSync(tmp, asset, { mode: 0o700 });
    renameSync(tmp, file);
  } catch (error) {
    rmSync(tmp, { force: true });
    if (!isVerified(file)) throw error;
  }
}

const loaded = { exports: {} };
process.dlopen(loaded, file);
module.exports = loaded.exports;
