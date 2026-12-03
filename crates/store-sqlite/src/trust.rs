//! `host_trust.db` (design §3): the host's authoritative trust state,
//! written only by cockpitd and never rebuilt. A file from another build
//! is refused rather than recreated: losing it loses the host's identity.

use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior};

use crate::db::configure;
use crate::layout::{OpenError, StoreRoot};

/// Layout version of `host_trust.db`.
pub const HOST_TRUST_DB_VERSION: i32 = 2;

const SCHEMA: &str = "
-- The host's Ed25519 secret key: its device and iroh node identity.
CREATE TABLE identity (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    secret_key BLOB NOT NULL CHECK (length(secret_key) = 32)
) STRICT;
-- The host's place in the Trust Ring, set by its enrollment: the Root key,
-- its DeviceCert and the AdminCert that issued it (frozen formats).
CREATE TABLE ring (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    root_key BLOB NOT NULL CHECK (length(root_key) = 32),
    host_cert BLOB NOT NULL,
    admin_cert BLOB NOT NULL
) STRICT;
-- Every verified AdminCert the host knows, to check CRL entries with.
CREATE TABLE admins (
    cert_id BLOB PRIMARY KEY CHECK (length(cert_id) = 16),
    cert BLOB NOT NULL
) STRICT;
-- Every revocation accepted, as one merged CRL.
CREATE TABLE crl (
    id INTEGER PRIMARY KEY CHECK (id = 0),
    crl BLOB NOT NULL
) STRICT;
-- PeerDirectory: the newest verified HostCard of every known host.
CREATE TABLE peers (
    host BLOB PRIMARY KEY CHECK (length(host) = 32),
    updated_at INTEGER NOT NULL,
    card BLOB NOT NULL
) STRICT;
-- Clients' push registrations.
CREATE TABLE push (
    device BLOB PRIMARY KEY CHECK (length(device) = 32),
    token TEXT NOT NULL,
    push_key BLOB NOT NULL CHECK (length(push_key) = 32),
    kid BLOB NOT NULL CHECK (length(kid) = 8),
    binding BLOB NOT NULL
) STRICT;
";

/// The host's place in the Trust Ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ring {
    pub root_key: [u8; 32],
    /// The host's `DeviceCert`.
    pub host_cert: Vec<u8>,
    /// The `AdminCert` that issued it.
    pub admin_cert: Vec<u8>,
}

/// A client's push registration (design §6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRegistration {
    pub device: [u8; 32],
    /// The FCM token.
    pub token: String,
    /// The device's X25519 push key.
    pub push_key: [u8; 32],
    /// Identifies `push_key`.
    pub kid: [u8; 8],
    /// The device key's signature binding token and push key.
    pub binding: Vec<u8>,
}

/// What [`HostTrust::put_card`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardStored {
    /// The card is new or newer than the one known.
    Stored,
    /// A card at least as new is known already.
    Older,
}

fn fixed<const N: usize>(bytes: Vec<u8>) -> rusqlite::Result<[u8; N]> {
    let len = bytes.len();
    bytes.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Blob,
            format!("{len} bytes, expected {N}").into(),
        )
    })
}

#[derive(Debug)]
pub struct HostTrust {
    conn: Connection,
}

impl HostTrust {
    /// Opens the host's trust store, creating it the first time with
    /// `new_secret()` as the host's key. The file is readable by its owner
    /// only on Unix; on Windows it inherits the data directory's ACL,
    /// private to the user under their profile.
    ///
    /// # Errors
    /// The file cannot be created or opened, or is from another build.
    pub fn open(
        root: &StoreRoot,
        new_secret: impl FnOnce() -> [u8; 32],
    ) -> Result<Self, OpenError> {
        let path = root.trust_path();
        let err = |source| OpenError::Sqlite {
            path: path.clone(),
            source,
        };
        fs::create_dir_all(root.path()).map_err(|source| OpenError::Io {
            path: root.path().to_owned(),
            source,
        })?;
        create_private(&path).map_err(|source| OpenError::Io {
            path: path.clone(),
            source,
        })?;
        let mut conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(err)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(err)?;
        configure(&conn, false).map_err(err)?;
        let version: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(err)?;
        match version {
            0 => {
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(err)?;
                tx.execute_batch(SCHEMA).map_err(err)?;
                tx.execute(
                    "INSERT INTO identity (id, secret_key) VALUES (0, ?1)",
                    [&new_secret()[..]],
                )
                .map_err(err)?;
                tx.pragma_update(None, "user_version", HOST_TRUST_DB_VERSION)
                    .map_err(err)?;
                tx.commit().map_err(err)?;
            }
            HOST_TRUST_DB_VERSION => {}
            found => {
                return Err(OpenError::VersionMismatch {
                    path,
                    found: format!("layout {found}"),
                    expected: format!("layout {HOST_TRUST_DB_VERSION}"),
                });
            }
        }
        Ok(Self { conn })
    }

    /// The host's secret key.
    ///
    /// # Errors
    /// The store is unreadable or holds no key.
    pub fn secret_key(&self) -> Result<[u8; 32], rusqlite::Error> {
        let key: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT secret_key FROM identity WHERE id = 0", [], |r| {
                r.get(0)
            })
            .optional()?;
        key.and_then(|k| k.try_into().ok())
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    /// The host's place in the Trust Ring; `None` before its enrollment.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn ring(&self) -> rusqlite::Result<Option<Ring>> {
        self.conn
            .query_row(
                "SELECT root_key, host_cert, admin_cert FROM ring WHERE id = 0",
                [],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .map(|(root, host_cert, admin_cert)| {
                Ok(Ring {
                    root_key: fixed(root)?,
                    host_cert,
                    admin_cert,
                })
            })
            .transpose()
    }

    /// Records the host's enrollment, with the Admins and CRL it came
    /// with. A host is enrolled once: to join another ring it needs a new
    /// identity, a new store.
    ///
    /// # Errors
    /// Already enrolled, or the store is unwritable.
    pub fn enroll(
        &mut self,
        ring: &Ring,
        admins: &[([u8; 16], Vec<u8>)],
        crl: &[u8],
    ) -> rusqlite::Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO ring (id, root_key, host_cert, admin_cert) VALUES (0, ?1, ?2, ?3)",
            rusqlite::params![&ring.root_key[..], ring.host_cert, ring.admin_cert],
        )?;
        for (id, cert) in admins {
            put_admin(&tx, id, cert)?;
        }
        put_crl(&tx, crl)?;
        tx.commit()
    }

    /// Every `AdminCert` known.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn admins(&self) -> rusqlite::Result<Vec<Vec<u8>>> {
        let mut stmt = self
            .conn
            .prepare("SELECT cert FROM admins ORDER BY cert_id")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }

    /// The merged CRL, once enrolled.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn crl(&self) -> rusqlite::Result<Option<Vec<u8>>> {
        self.conn
            .query_row("SELECT crl FROM crl WHERE id = 0", [], |r| r.get(0))
            .optional()
    }

    /// Keeps `crl`, the ring's merged revocations, and the Admins that
    /// signed its entries. Revocations only grow: the caller merges.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn set_crl(&mut self, crl: &[u8], issuers: &[([u8; 16], Vec<u8>)]) -> rusqlite::Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (id, cert) in issuers {
            put_admin(&tx, id, cert)?;
        }
        put_crl(&tx, crl)?;
        tx.commit()
    }

    /// Every known host's newest card.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn cards(&self) -> rusqlite::Result<Vec<Vec<u8>>> {
        let mut stmt = self.conn.prepare("SELECT card FROM peers ORDER BY host")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }

    /// Keeps `card` (already verified) unless one at least as new is
    /// known for `host`.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn put_card(
        &mut self,
        host: &[u8; 32],
        updated_at: u64,
        card: &[u8],
    ) -> rusqlite::Result<CardStored> {
        let updated_at = i64::try_from(updated_at)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let changed = self.conn.execute(
            "INSERT INTO peers (host, updated_at, card) VALUES (?1, ?2, ?3)
             ON CONFLICT (host) DO UPDATE SET updated_at = excluded.updated_at,
                 card = excluded.card
             WHERE excluded.updated_at > peers.updated_at",
            rusqlite::params![&host[..], updated_at, card],
        )?;
        Ok(if changed == 0 {
            CardStored::Older
        } else {
            CardStored::Stored
        })
    }

    /// Forgets a host, revoked say.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn forget_card(&mut self, host: &[u8; 32]) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM peers WHERE host = ?1", [&host[..]])
            .map(drop)
    }

    /// Every push registration.
    ///
    /// # Errors
    /// The store is unreadable.
    pub fn registrations(&self) -> rusqlite::Result<Vec<PushRegistration>> {
        let mut stmt = self
            .conn
            .prepare("SELECT device, token, push_key, kid, binding FROM push ORDER BY device")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, Vec<u8>>(3)?,
                r.get(4)?,
            ))
        })?;
        rows.map(|row| {
            let (device, token, push_key, kid, binding) = row?;
            Ok(PushRegistration {
                device: fixed(device)?,
                token,
                push_key: fixed(push_key)?,
                kid: fixed(kid)?,
                binding,
            })
        })
        .collect()
    }

    /// Registers a device for pushes, replacing its earlier registration.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn register(&mut self, registration: &PushRegistration) -> rusqlite::Result<()> {
        self.conn
            .execute(
                "INSERT INTO push (device, token, push_key, kid, binding)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (device) DO UPDATE SET token = excluded.token,
                     push_key = excluded.push_key, kid = excluded.kid,
                     binding = excluded.binding",
                rusqlite::params![
                    &registration.device[..],
                    registration.token,
                    &registration.push_key[..],
                    &registration.kid[..],
                    registration.binding
                ],
            )
            .map(drop)
    }

    /// Drops `device`'s registration if it still uses `token`: a token the
    /// push service gave up on. A newer registration is kept.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn token_invalidated(&mut self, device: &[u8; 32], token: &str) -> rusqlite::Result<bool> {
        self.conn
            .execute(
                "DELETE FROM push WHERE device = ?1 AND token = ?2",
                rusqlite::params![&device[..], token],
            )
            .map(|n| n > 0)
    }

    /// Drops every registration of `device`: it was revoked.
    ///
    /// # Errors
    /// The store is unwritable.
    pub fn unregister(&mut self, device: &[u8; 32]) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM push WHERE device = ?1", [&device[..]])
            .map(drop)
    }
}

fn put_admin(tx: &rusqlite::Transaction<'_>, id: &[u8; 16], cert: &[u8]) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO admins (cert_id, cert) VALUES (?1, ?2)",
        rusqlite::params![&id[..], cert],
    )
    .map(drop)
}

fn put_crl(tx: &rusqlite::Transaction<'_>, crl: &[u8]) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO crl (id, crl) VALUES (0, ?1)
         ON CONFLICT (id) DO UPDATE SET crl = excluded.crl",
        [crl],
    )
    .map(drop)
}

/// Creates the file if it is missing, owner-only on Unix, before SQLite
/// opens it (SQLite gives its `-wal` and `-shm` files the same mode).
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}
