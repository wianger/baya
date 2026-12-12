use std::collections::BTreeSet;
use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Read, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use core_ports::{BlobStore, PortError, PortResult};
use core_schema::event::BlobRef;
use core_schema::ids::BlobHash;
use futures::channel::oneshot;

use crate::layout::{blob_path, unhex};

/// zstd level for stored blobs (design §3).
const ZSTD_LEVEL: i32 = 3;
/// Shared by puts, exclusive for a deletion; lives in `blobs/`.
const LOCK_FILE: &str = ".lock";

/// Blobs as zstd files under `blobs/`, named by the BLAKE3 hash of their
/// uncompressed bytes.
///
/// Sweeping never deletes a blob that is being stored. Every `put` holds a
/// shared lock on `blobs/.lock` (across processes) while it refreshes an
/// existing file's modification time or writes a new one; the sweep deletes
/// a file only under the exclusive lock, after reading its age again. So a
/// `put` either finishes first, and the sweep sees a fresh file, or starts
/// after the deletion and writes the file anew. Files are never moved, so
/// a blob the sweep keeps is readable throughout.
#[derive(Clone, Debug)]
pub struct FileBlobStore {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    dir: PathBuf,
    counter: AtomicU64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lock {
    Shared,
    Exclusive,
}

fn io_err(e: &io::Error) -> PortError {
    PortError::Io(e.to_string())
}

/// Runs blocking file work off the caller's executor.
fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> PortResult<T> + Send + 'static,
) -> impl Future<Output = PortResult<T>> + Send {
    let (reply, result) = oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("blob io".to_owned())
        .spawn(move || {
            let _ = reply.send(work());
        });
    async move {
        spawned.map_err(|e| io_err(&e))?;
        result.await.map_err(|_| PortError::Closed)?
    }
}

/// Decompresses a stored blob, stopping as soon as it exceeds `size`, and
/// checks it against `hash`. Use it wherever a blob arrives from elsewhere:
/// the announced size is the hard limit against decompression bombs.
///
/// # Errors
/// [`PortError::Corrupt`] when the stream is not zstd, is not exactly
/// `size` bytes when decompressed, or does not hash to `hash`.
pub fn decode_verified(compressed: impl Read, hash: BlobHash, size: u64) -> PortResult<Vec<u8>> {
    let corrupt = |reason: String| PortError::Corrupt(reason);
    let decoder =
        zstd::stream::read::Decoder::new(compressed).map_err(|e| corrupt(e.to_string()))?;
    let mut bytes = Vec::with_capacity(usize::try_from(size.min(1 << 20)).unwrap_or(0));
    decoder
        .take(size.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| corrupt(format!("zstd: {e}")))?;
    if bytes.len() as u64 != size {
        return Err(corrupt(format!(
            "blob is {}{} bytes, {size} announced",
            if bytes.len() as u64 > size {
                "over "
            } else {
                ""
            },
            bytes.len().min(usize::try_from(size).unwrap_or(usize::MAX)),
        )));
    }
    if blake3::hash(&bytes).as_bytes() != &hash.0 {
        return Err(corrupt("blob does not match its hash".to_owned()));
    }
    Ok(bytes)
}

/// Last stored more than `grace` ago. A missing file is not old, and a
/// clock step backwards makes files look new, which only delays GC.
fn is_old(path: &Path, grace: Duration) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|modified| {
            SystemTime::now()
                .duration_since(modified)
                .unwrap_or(Duration::ZERO)
                >= grace
        })
}

/// Makes the blob at `path` look freshly stored, if it is there.
fn touch(path: &Path) -> io::Result<()> {
    File::options()
        .write(true)
        .open(path)?
        .set_modified(SystemTime::now())
}

/// Makes a rename into `dir` durable. Windows cannot open a directory for
/// flushing; it persists the rename with the file's own flush.
fn sync_dir(dir: &Path) -> io::Result<()> {
    if cfg!(unix) {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

impl Inner {
    fn unique(&self) -> String {
        format!(
            "{}-{}",
            std::process::id(),
            self.counter.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Takes the store lock; released when the returned file is dropped.
    /// Each call opens its own handle, so locks taken by different threads
    /// are independent.
    fn lock(&self, kind: Lock) -> io::Result<File> {
        crate::layout::create_private_dir(&self.dir)?;
        let path = self.dir.join(LOCK_FILE);
        crate::layout::create_private(&path)?;
        let file = File::options().write(true).open(path)?;
        match kind {
            Lock::Shared => file.lock_shared()?,
            Lock::Exclusive => file.lock()?,
        }
        Ok(file)
    }

    fn put(&self, bytes: &[u8], hash: BlobHash) -> io::Result<()> {
        let path = blob_path(&self.dir, hash);
        let _shared = self.lock(Lock::Shared)?;
        if touch(&path).is_ok() {
            return Ok(());
        }
        let tmp_dir = self.dir.join("tmp");
        crate::layout::create_private_dir(&tmp_dir)?;
        let tmp = tmp_dir.join(self.unique());
        let written = (|| {
            let mut file = crate::layout::create_new_private(&tmp)?;
            file.write_all(&zstd::bulk::compress(bytes, ZSTD_LEVEL)?)?;
            file.sync_all()?;
            let parent = path.parent().expect("blob paths have a parent");
            crate::layout::create_private_dir(parent)?;
            fs::rename(&tmp, &path)?;
            sync_dir(parent)
        })();
        match written {
            Ok(()) => Ok(()),
            // Windows refuses to rename over a file a concurrent put just
            // wrote; it has the same content and no sweep can remove it
            // while we hold the shared lock.
            Err(_) if path.exists() => {
                let _ = fs::remove_file(&tmp);
                Ok(())
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    fn keep(&self, hash: BlobHash) -> io::Result<bool> {
        // Shared, so no sweep decides on its age meanwhile.
        let _shared = self.lock(Lock::Shared)?;
        match touch(&blob_path(&self.dir, hash)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn get(&self, hash: BlobHash, size: u64) -> PortResult<Vec<u8>> {
        let file = match File::open(blob_path(&self.dir, hash)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(PortError::NotFound),
            Err(e) => return Err(io_err(&e)),
        };
        decode_verified(io::BufReader::new(file), hash, size)
    }

    fn sweep(&self, marked: &BTreeSet<BlobHash>, grace: Duration) -> io::Result<u32> {
        let mut removed = 0;
        let shards = match fs::read_dir(&self.dir) {
            Ok(shards) => shards,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
        };
        for shard in shards {
            let shard = shard?;
            let shard_name = shard.file_name();
            let Some(shard_name) = shard_name.to_str() else {
                continue;
            };
            if shard_name == "tmp" {
                // Under the exclusive lock no put is writing: whatever is
                // in tmp/ was abandoned by a crash.
                let _exclusive = self.lock(Lock::Exclusive)?;
                for file in fs::read_dir(shard.path())? {
                    let _ = fs::remove_file(file?.path());
                }
                continue;
            }
            let Some([first]) = unhex::<1>(shard_name) else {
                continue;
            };
            for file in fs::read_dir(shard.path())? {
                let path = file?.path();
                let Some(rest) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(unhex::<31>)
                else {
                    continue;
                };
                let mut bytes = [0; 32];
                bytes[0] = first;
                bytes[1..].copy_from_slice(&rest);
                if marked.contains(&BlobHash(bytes)) || !is_old(&path, grace) {
                    continue;
                }
                let _exclusive = self.lock(Lock::Exclusive)?;
                // A put may have refreshed it since the first look.
                if is_old(&path, grace) && fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

impl FileBlobStore {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir: dir.into(),
                counter: AtomicU64::new(0),
            }),
        }
    }
}

impl BlobStore for FileBlobStore {
    fn put(
        &self,
        bytes: Vec<u8>,
        mime: String,
    ) -> impl Future<Output = PortResult<BlobRef>> + Send {
        let inner = self.inner.clone();
        blocking(move || {
            let hash = BlobHash(*blake3::hash(&bytes).as_bytes());
            inner.put(&bytes, hash).map_err(|e| io_err(&e))?;
            Ok(BlobRef {
                hash,
                size: bytes.len() as u64,
                mime,
                preview: None,
            })
        })
    }

    fn get(&self, hash: BlobHash, size: u64) -> impl Future<Output = PortResult<Vec<u8>>> + Send {
        let inner = self.inner.clone();
        blocking(move || inner.get(hash, size))
    }

    fn keep(&self, hash: BlobHash) -> impl Future<Output = PortResult<bool>> + Send {
        let inner = self.inner.clone();
        blocking(move || inner.keep(hash).map_err(|e| io_err(&e)))
    }

    fn sweep(
        &self,
        marked: BTreeSet<BlobHash>,
        grace: Duration,
    ) -> impl Future<Output = PortResult<u32>> + Send {
        let inner = self.inner.clone();
        blocking(move || inner.sweep(&marked, grace).map_err(|e| io_err(&e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;

    fn hash(bytes: &[u8]) -> BlobHash {
        BlobHash(*blake3::hash(bytes).as_bytes())
    }

    #[test]
    fn decompression_stops_at_the_announced_size() {
        // 64 MiB of zeros compresses to a few KiB: a bomb for a small limit.
        let bomb = zstd::bulk::compress(&vec![0; 64 << 20], ZSTD_LEVEL).unwrap();
        assert!(bomb.len() < 64 << 10);
        let result = decode_verified(&bomb[..], hash(&[0; 16]), 16);
        assert!(
            matches!(result, Err(PortError::Corrupt(ref m)) if m.contains("over 16")),
            "{result:?}"
        );
        assert!(matches!(
            decode_verified(&b"not zstd"[..], hash(b""), 0),
            Err(PortError::Corrupt(_))
        ));
        let ok = zstd::bulk::compress(b"hello", ZSTD_LEVEL).unwrap();
        assert_eq!(
            decode_verified(&ok[..], hash(b"hello"), 5).unwrap(),
            b"hello"
        );
        assert!(matches!(
            decode_verified(&ok[..], hash(b"hellO"), 5),
            Err(PortError::Corrupt(_))
        ));
    }

    #[test]
    fn files_are_compressed_sharded_and_sweep_cleans_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileBlobStore::new(dir.path());
        let data = vec![b'a'; 100_000];
        let blob = block_on(store.put(data, "text/plain".to_owned())).unwrap();
        let path = blob_path(dir.path(), blob.hash);
        assert!(
            fs::metadata(&path).unwrap().len() < 1_000,
            "stored compressed"
        );
        assert_eq!(path.parent().unwrap().file_name().unwrap().len(), 2);

        let shard = path.parent().unwrap();
        fs::write(dir.path().join("tmp").join("1-99"), b"").unwrap();
        fs::write(shard.join("unrelated"), b"").unwrap();
        let marked: BTreeSet<BlobHash> = [blob.hash].into();
        assert_eq!(block_on(store.sweep(marked, Duration::ZERO)).unwrap(), 0);
        assert!(path.exists());
        assert!(!dir.path().join("tmp").join("1-99").exists());
        assert!(
            shard.join("unrelated").exists(),
            "unknown files are left alone"
        );
        assert!(dir.path().join(LOCK_FILE).exists());
    }

    #[test]
    fn a_put_waits_for_a_deletion_and_rewrites_the_blob() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileBlobStore::new(dir.path());
        let blob = block_on(store.put(b"again".to_vec(), "text/plain".to_owned())).unwrap();
        let exclusive = store.inner.lock(Lock::Exclusive).unwrap();
        let put = std::thread::spawn({
            let store = store.clone();
            move || block_on(store.put(b"again".to_vec(), "text/plain".to_owned())).unwrap()
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!put.is_finished(), "put waits for the sweep's lock");
        fs::remove_file(blob_path(dir.path(), blob.hash)).unwrap();
        drop(exclusive);
        put.join().unwrap();
        assert_eq!(block_on(store.get(blob.hash, 5)).unwrap(), b"again");
    }
}
