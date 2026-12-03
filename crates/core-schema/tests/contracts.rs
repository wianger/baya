//! Golden vectors in `contracts/`. Every vector is rebuilt here from fixed
//! inputs (documented in `contracts/README.md`) with real cryptography and
//! compared byte for byte with the committed file. `COCKPIT_BLESS=1` (or
//! `cargo xtask gen-contracts`) rewrites the files instead; that is the only
//! way to change them.

use std::path::PathBuf;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use core_schema::frozen::backup::{
    ARGON2_ITERATIONS, ARGON2_MEMORY_KIB, ARGON2_PARALLELISM, RootBackup,
};
use core_schema::frozen::cert::{AdminCert, DeviceCert, DeviceRole, Label};
use core_schema::frozen::crl::{Crl, Revocation};
use core_schema::frozen::hello::{BuildVersion, Chain, Hello, Partial, Reject, RejectReason};
use core_schema::ids::{CertId, UnixMillis};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

const BUILD_VERSION: &str = "0.1.0+contracts";
const PASSPHRASE: &[u8] = b"correct horse battery staple";
const ISSUED_AT: UnixMillis = UnixMillis(1_764_720_000_000);

/// `SHA-256("cockpit/test-vector/" ‖ label)`.
fn derive(label: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"cockpit/test-vector/")
        .chain_update(label)
        .finalize()
        .into()
}

fn key(label: &str) -> SigningKey {
    SigningKey::from_bytes(&derive(label))
}

fn id(label: &str) -> CertId {
    CertId(derive(label)[..16].try_into().unwrap())
}

fn verify(public: &[u8; 32], message: &[u8], signature: &[u8; 64]) {
    VerifyingKey::from_bytes(public)
        .unwrap()
        .verify_strict(message, &Signature::from_bytes(signature))
        .expect("signature verifies");
}

struct Fixture {
    root: SigningKey,
    admin_signing: SigningKey,
    admin: AdminCert,
    host: DeviceCert,
}

fn fixture() -> Fixture {
    let root = key("root");
    let admin_signing = key("admin-signing");
    let mut admin = AdminCert {
        cert_id: id("admin-cert"),
        issued_at: ISSUED_AT,
        node_key: key("admin-node").verifying_key().to_bytes(),
        signing_key: admin_signing.verifying_key().to_bytes(),
        label: Label::new("Pixel 10a").unwrap(),
        signature: [0; 64],
    };
    admin.signature = root.sign(&admin.signed_bytes()).to_bytes();
    let mut host = DeviceCert {
        cert_id: id("host-cert"),
        issuer: admin.cert_id,
        role: DeviceRole::Host,
        issued_at: UnixMillis(ISSUED_AT.0 + 1),
        device_key: key("host-node").verifying_key().to_bytes(),
        label: Label::new("工作站 workstation").unwrap(),
        signature: [0; 64],
    };
    host.signature = admin_signing.sign(&host.signed_bytes()).to_bytes();
    Fixture {
        root,
        admin_signing,
        admin,
        host,
    }
}

fn revocation(cert_id: CertId, issuer: CertId, signer: &SigningKey) -> Revocation {
    let mut r = Revocation {
        cert_id,
        issuer,
        revoked_at: UnixMillis(ISSUED_AT.0 + 10),
        signature: [0; 64],
    };
    r.signature = signer.sign(&r.signed_bytes()).to_bytes();
    r
}

fn backup(root: &SigningKey) -> RootBackup {
    let salt: [u8; 16] = derive("backup-salt")[..16].try_into().unwrap();
    let nonce: [u8; 24] = derive("backup-nonce")[..24].try_into().unwrap();
    let params = Params::new(
        ARGON2_MEMORY_KIB,
        ARGON2_ITERATIONS,
        ARGON2_PARALLELISM.into(),
        Some(32),
    )
    .unwrap();
    let mut kek = [0; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(PASSPHRASE, &salt, &mut kek)
        .unwrap();
    let mut backup = RootBackup {
        salt,
        nonce,
        root_public_key: root.verifying_key().to_bytes(),
        ciphertext: [0; 48],
    };
    let cipher = XChaCha20Poly1305::new(&kek.into());
    let aad = backup.aad();
    let sealed = cipher
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &root.to_bytes(),
                aad: &aad,
            },
        )
        .unwrap();
    backup.ciphertext = sealed.try_into().unwrap();
    // The vector must open again with the documented passphrase.
    let opened = cipher
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &backup.ciphertext,
                aad: &aad,
            },
        )
        .unwrap();
    assert_eq!(opened, root.to_bytes());
    backup
}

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
fn certificates() {
    let f = fixture();
    verify(
        &f.root.verifying_key().to_bytes(),
        &f.admin.signed_bytes(),
        &f.admin.signature,
    );
    verify(
        &f.admin.signing_key,
        &f.host.signed_bytes(),
        &f.host.signature,
    );
    assert_eq!(AdminCert::decode(&f.admin.encode()).unwrap(), f.admin);
    assert_eq!(DeviceCert::decode(&f.host.encode()).unwrap(), f.host);
    check("admin_cert.bin", &f.admin.encode());
    check("device_cert_host.bin", &f.host.encode());
}

#[test]
fn crl() {
    let f = fixture();
    let mut crl = Crl::default();
    // The Root revokes an Admin; the Admin revokes a client it issued.
    crl.insert(revocation(id("lost-admin-cert"), CertId::ROOT, &f.root))
        .unwrap();
    crl.insert(revocation(
        id("lost-client-cert"),
        f.admin.cert_id,
        &f.admin_signing,
    ))
    .unwrap();
    let bytes = crl.encode();
    let decoded = Crl::decode(&bytes).unwrap();
    assert_eq!(decoded, crl);
    for entry in decoded.entries() {
        let signer = if entry.issuer == CertId::ROOT {
            f.root.verifying_key().to_bytes()
        } else {
            f.admin.signing_key
        };
        verify(&signer, &entry.signed_bytes(), &entry.signature);
    }
    check("crl.bin", &bytes);
}

#[test]
fn root_backup() {
    let f = fixture();
    let backup = backup(&f.root);
    assert_eq!(RootBackup::decode(&backup.encode()).unwrap(), backup);
    check("root_backup.bin", &backup.encode());
}

#[test]
fn hello_and_reject() {
    let f = fixture();
    let host = Hello {
        schema_hash: core_schema::SCHEMA_HASH,
        build_version: BuildVersion::new(BUILD_VERSION).unwrap(),
        certs: Chain::Device(f.admin.clone(), f.host.clone()).to_slots(),
    };
    let admin = Hello {
        schema_hash: core_schema::SCHEMA_HASH,
        build_version: BuildVersion::new(BUILD_VERSION).unwrap(),
        certs: Chain::Admin(f.admin.clone()).to_slots(),
    };
    for (name, hello) in [("hello.bin", &host), ("hello_admin.bin", &admin)] {
        let bytes = hello.encode();
        assert_eq!(
            Hello::decode_partial(&bytes).unwrap(),
            Partial::Complete(hello.clone(), bytes.len())
        );
        check(name, &bytes);
    }
    assert_eq!(
        host.chain().unwrap(),
        Chain::Device(f.admin.clone(), f.host)
    );
    assert_eq!(admin.chain().unwrap(), Chain::Admin(f.admin));

    let reject = Reject {
        reason: RejectReason::VersionMismatch,
        build_version: BuildVersion::new(BUILD_VERSION).unwrap(),
    };
    check("reject.bin", &reject.encode());
}

/// The outer frame never depends on the schema: a Hello from a build with
/// another schema and unknown certificate formats still decodes, so the
/// version check can run before anything else.
#[test]
fn hello_from_another_schema_still_decodes() {
    let foreign = Hello {
        schema_hash: [0xee; 32],
        build_version: BuildVersion::new("99.0.0").unwrap(),
        certs: core_schema::frozen::hello::CertSlots::Two(
            b"CKA9 future admin cert".to_vec(),
            vec![7; 300],
        ),
    };
    let bytes = foreign.encode();
    let Partial::Complete(decoded, _) = Hello::decode_partial(&bytes).unwrap() else {
        panic!("incomplete")
    };
    assert_ne!(decoded.schema_hash, core_schema::SCHEMA_HASH);
    assert_eq!(decoded.build_version.as_str(), "99.0.0");
    assert!(decoded.chain().is_err());
}
