//! Golden vectors in `contracts/`. Every vector is rebuilt here from fixed
//! inputs (documented in `contracts/README.md`) and compared byte for byte
//! with the committed file. `COCKPIT_BLESS=1` (or `cargo xtask
//! gen-contracts`) rewrites the files instead; that is the only way to
//! change them.

use std::path::PathBuf;

use core_schema::frozen::hello::{BuildVersion, Hello, Partial, Reject, RejectReason};

const BUILD_VERSION: &str = "0.1.0+contracts";

fn contracts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts")
}

fn check(name: &str, bytes: &[u8]) {
    let path = contracts_dir().join(name);
    if std::env::var_os("COCKPIT_BLESS").is_some() {
        std::fs::write(&path, bytes).unwrap();
        return;
    }
    let committed = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("{}: {e}; run `cargo xtask gen-contracts`", path.display()));
    assert!(
        committed == bytes,
        "{name} no longer matches the code; if the change is intended run `cargo xtask gen-contracts` and commit"
    );
}

#[test]
fn schema_hash_is_locked() {
    check(
        "schema_hash.txt",
        format!("{}\n", core_schema::schema_hash_hex()).as_bytes(),
    );
}

#[test]
fn worker_schema_hash_is_locked() {
    let hex = core_schema::worker::WORKER_SCHEMA_HASH.iter().fold(
        String::with_capacity(65),
        |mut s, b| {
            use std::fmt::Write as _;
            let _ = write!(s, "{b:02x}");
            s
        },
    );
    check("worker_schema_hash.txt", format!("{hex}\n").as_bytes());
}

#[test]
fn push_schema_hash_is_locked() {
    let hex = core_schema::hex::hex(&core_schema::push::PUSH_SCHEMA_HASH);
    check("push_schema_hash.txt", format!("{hex}\n").as_bytes());
}

#[test]
fn hello_and_reject() {
    let hello = Hello {
        schema_hash: core_schema::SCHEMA_HASH,
        build_version: BuildVersion::new(BUILD_VERSION).unwrap(),
    };
    let bytes = hello.encode();
    assert_eq!(
        Hello::decode_partial(&bytes).unwrap(),
        Partial::Complete(hello, bytes.len())
    );
    check("hello.bin", &bytes);

    let reject = Reject {
        reason: RejectReason::VersionMismatch,
        build_version: BuildVersion::new(BUILD_VERSION).unwrap(),
    };
    check("reject.bin", &reject.encode());
}

/// The outer frame never depends on the schema: a Hello from a build with
/// another schema still decodes, so the version check can run before
/// anything else.
#[test]
fn hello_from_another_schema_still_decodes() {
    let foreign = Hello {
        schema_hash: [0xee; 32],
        build_version: BuildVersion::new("99.0.0").unwrap(),
    };
    let bytes = foreign.encode();
    let Partial::Complete(decoded, _) = Hello::decode_partial(&bytes).unwrap() else {
        panic!("incomplete")
    };
    assert_ne!(decoded.schema_hash, core_schema::SCHEMA_HASH);
    assert_eq!(decoded.build_version.as_str(), "99.0.0");
}
