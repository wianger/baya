//! What the relay keeps in its directory: `relay.key`, its node's secret
//! key, made on the first start; `crl.bin`, the newest CRL it merged, so a
//! host revoked before a restart stays refused after it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use core_schema::codec;
use core_schema::frozen::cert::AdminCert;
use core_schema::frozen::crl::Crl;
use net_iroh::TrustRing;
use serde::{Deserialize, Serialize};

const KEY: &str = "relay.key";
const CRL: &str = "crl.bin";

#[derive(Serialize, Deserialize)]
struct Kept {
    /// Frozen format.
    crl: Vec<u8>,
    /// The `AdminCert`s that check it, frozen format.
    issuers: Vec<Vec<u8>>,
}

#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    /// One write of `crl.bin` at a time, each of the ring as it is then.
    writing: Mutex<()>,
}

impl Store {
    #[must_use]
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            writing: Mutex::new(()),
        }
    }

    /// The node's secret key, made on the first call.
    ///
    /// # Errors
    /// The file cannot be read or made, or is not a key.
    pub fn secret_key(&self) -> Result<[u8; 32], String> {
        let path = self.dir.join(KEY);
        match std::fs::read(&path) {
            Ok(bytes) => bytes
                .try_into()
                .map_err(|_| format!("{} is not a 32-byte key", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut key = [0; 32];
                getrandom::fill(&mut key).map_err(|e| e.to_string())?;
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                let mut file = options
                    .open(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                file.write_all(&key)
                    .and_then(|()| file.sync_all())
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                Ok(key)
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// The ring under `root_key`, with the CRL kept from earlier runs.
    ///
    /// # Errors
    /// The key is invalid, or the kept CRL does not verify.
    pub fn ring(&self, root_key: [u8; 32]) -> Result<TrustRing, String> {
        let mut ring = TrustRing::new(root_key).map_err(|e| e.to_string())?;
        let path = self.dir.join(CRL);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ring),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let invalid = |e: String| format!("{}: {e}", path.display());
        let kept: Kept = codec::decode(&bytes).map_err(|e| invalid(e.to_string()))?;
        let crl = Crl::decode(&kept.crl).map_err(|e| invalid(e.to_string()))?;
        let issuers = kept
            .issuers
            .iter()
            .map(|bytes| AdminCert::decode(bytes))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| invalid(e.to_string()))?;
        ring.merge(&crl, &issuers)
            .map_err(|e| invalid(e.to_string()))?;
        Ok(ring)
    }

    /// Writes the CRL of the ring `now` returns, atomically.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn keep(&self, now: impl FnOnce() -> TrustRing) -> Result<(), String> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let ring = now();
        let kept = Kept {
            crl: ring.crl().encode(),
            issuers: ring.admins().map(AdminCert::encode).collect(),
        };
        let path = self.dir.join(CRL);
        let temp = self.dir.join(format!("{CRL}.new"));
        let write = || -> std::io::Result<()> {
            let mut file = std::fs::File::create(&temp)?;
            file.write_all(&codec::encode(&kept))?;
            file.sync_all()?;
            std::fs::rename(&temp, &path)
        };
        write().map_err(|e| format!("{}: {e}", path.display()))
    }
}
