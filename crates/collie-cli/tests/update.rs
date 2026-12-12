//! `collie update` against a release served from memory: what it
//! trusts, what it installs, and what it puts back when anything fails.

use collie_config::status::{Network, Why};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
use base64::Engine as _;
use collie_cli::ready::Back;
use collie_cli::update::{
    self, DOWNLOADS, Outside, PROGRAMS, RELEASES, Updated, Version, asset, digests, newest,
};

const PLATFORM: &str = "linux-x86_64";
const OURS: Version = Version(0, 1, 0);

struct Fake {
    files: BTreeMap<String, Vec<u8>>,
    /// What each restart answers, in turn.
    restarts: RefCell<Vec<Result<Option<Back>, String>>>,
    fetched: RefCell<Vec<String>>,
}

impl Outside for Fake {
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        self.fetched.borrow_mut().push(url.to_owned());
        let body = self.files.get(url).cloned().ok_or(format!("404 {url}"))?;
        if body.len() as u64 > limit {
            return Err("too large".to_owned());
        }
        Ok(body)
    }

    /// A fake program is the text it prints.
    fn version_of(&self, path: &Path) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }

    fn restart(&self, _: &Version) -> Result<Option<Back>, String> {
        self.restarts.borrow_mut().remove(0)
    }
}

struct Signer(Ed25519KeyPair);

impl Signer {
    fn new() -> Self {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&aws_lc_rs::rand::SystemRandom::new()).unwrap();
        Self(Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap())
    }

    fn key(&self) -> [u8; 32] {
        self.0.public_key().as_ref().try_into().unwrap()
    }

    fn sign(&self, bytes: &[u8]) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .encode(self.0.sign(bytes).as_ref())
            .into_bytes()
    }
}

/// A release of `version` whose programs print `said(program)`.
fn release(signer: &Signer, version: &str, said: impl Fn(&str) -> String) -> Fake {
    let tag = format!("collie-v{version}");
    let url = |name: &str| format!("{DOWNLOADS}{tag}/{name}");
    let mut files = BTreeMap::new();
    let mut sums = String::new();
    let mut assets = Vec::new();
    for program in PROGRAMS {
        let name = asset(program, PLATFORM);
        let bytes = said(program).into_bytes();
        writeln!(sums, "{}  {name}", update::sha256(&bytes)).unwrap();
        files.insert(url(&name), bytes);
        assets.push(name);
    }
    files.insert(url("SHA256SUMS.sig"), signer.sign(sums.as_bytes()));
    files.insert(url("SHA256SUMS"), sums.into_bytes());
    assets.extend(["SHA256SUMS".to_owned(), "SHA256SUMS.sig".to_owned()]);
    let listing = serde_json::json!([
        // Other projects' tags, drafts and pre-releases are passed over.
        {"tag_name": "host-v9.9.9", "draft": false, "prerelease": false, "assets": []},
        {"tag_name": "collie-v9.0.0", "draft": true, "prerelease": false, "assets": []},
        {"tag_name": "collie-v8.0.0", "draft": false, "prerelease": true, "assets": []},
        {"tag_name": tag, "draft": false, "prerelease": false, "assets": assets.iter().map(|name| {
            serde_json::json!({"name": name, "browser_download_url": url(name)})
        }).collect::<Vec<_>>()},
    ]);
    files.insert(
        format!("{RELEASES}?per_page=100&page=1"),
        serde_json::to_vec(&listing).unwrap(),
    );
    Fake {
        files,
        restarts: RefCell::new(vec![Ok(Some(joined()))]),
        fetched: RefCell::new(Vec::new()),
    }
}

fn honest(version: &'static str) -> impl Fn(&str) -> String {
    move |program| format!("{program} {version}\n")
}

/// A program's file name on this platform.
fn exe(program: &str) -> String {
    format!("{program}{}", std::env::consts::EXE_SUFFIX)
}

/// A directory holding the 0.1.0 programs.
fn installed() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for program in PROGRAMS {
        std::fs::write(dir.path().join(exe(program)), format!("{program} 0.1.0\n")).unwrap();
    }
    dir
}

/// Every file in `dir` and what it holds.
fn files(dir: &Path) -> BTreeMap<String, String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                std::fs::read_to_string(e.path()).unwrap(),
            )
        })
        .collect()
}

#[test]
fn a_signed_release_replaces_every_program_and_restarts_collied() {
    let signer = Signer::new();
    let fake = release(&signer, "0.2.0", honest("0.2.0"));
    let dir = installed();
    let done = update::update(&fake, dir.path(), OURS, PLATFORM, &signer.key()).unwrap();
    assert_eq!(
        done,
        Updated::Installed {
            from: OURS,
            to: Version(0, 2, 0),
            restarted: Some(joined())
        }
    );
    let now = files(dir.path());
    for program in PROGRAMS {
        assert_eq!(now[&exe(program)], format!("{program} 0.2.0\n"));
        assert_eq!(
            now[&format!("{}.0.1.0.old", exe(program))],
            format!("{program} 0.1.0\n")
        );
    }
    assert_eq!(now.len(), 8, "{now:?}");
    // Every download came from the release.
    assert!(
        fake.fetched
            .borrow()
            .iter()
            .all(|u| u.starts_with(DOWNLOADS) || u.starts_with(RELEASES))
    );

    // The next update clears what the last one set aside.
    let fake = release(&signer, "0.3.0", honest("0.3.0"));
    update::update(&fake, dir.path(), Version(0, 2, 0), PLATFORM, &signer.key()).unwrap();
    let now = files(dir.path());
    assert_eq!(now.len(), 8, "{now:?}");
    assert!(now.contains_key(&format!("{}.0.2.0.old", exe("collied"))));
}

#[test]
fn nothing_newer_changes_nothing() {
    let signer = Signer::new();
    let fake = release(&signer, "0.1.0", honest("0.1.0"));
    let dir = installed();
    let before = files(dir.path());
    assert_eq!(
        update::update(&fake, dir.path(), OURS, PLATFORM, &signer.key()),
        Ok(Updated::Current(OURS))
    );
    assert_eq!(files(dir.path()), before);
    // Not even the sums were fetched.
    assert_eq!(fake.fetched.borrow().len(), 1);
}

/// `update` fails with a message containing `why`, and `dir` is as before.
fn refused(fake: &Fake, key: &[u8; 32], why: &str) {
    let dir = installed();
    let before = files(dir.path());
    let error = update::update(fake, dir.path(), OURS, PLATFORM, key).unwrap_err();
    assert!(error.contains(why), "{error}");
    assert_eq!(files(dir.path()), before);
}

#[test]
fn a_release_signed_by_another_key_is_refused() {
    let signer = Signer::new();
    let fake = release(&signer, "0.2.0", honest("0.2.0"));
    refused(&fake, &Signer::new().key(), "not signed by the release key");
}

#[test]
fn a_release_without_a_signature_is_refused() {
    let signer = Signer::new();
    let mut fake = release(&signer, "0.2.0", honest("0.2.0"));
    fake.files.retain(|url, _| !url.ends_with("SHA256SUMS.sig"));
    refused(&fake, &signer.key(), "SHA256SUMS.sig");
}

#[test]
fn a_program_that_does_not_match_its_digest_is_refused() {
    let signer = Signer::new();
    let mut fake = release(&signer, "0.2.0", honest("0.2.0"));
    let url = fake
        .files
        .keys()
        .find(|u| u.ends_with("acp-worker-linux-x86_64"))
        .unwrap()
        .clone();
    fake.files
        .insert(url, b"acp-worker 0.2.0 but changed\n".to_vec());
    refused(&fake, &signer.key(), "does not match its digest");
}

#[test]
fn a_program_that_is_not_the_release_is_refused() {
    let signer = Signer::new();
    // Signed and matching, but collie-desktop says another version.
    let fake = release(&signer, "0.2.0", |program| {
        if program == "collie-desktop" {
            "collie-desktop 0.1.9\n".to_owned()
        } else {
            format!("{program} 0.2.0\n")
        }
    });
    refused(&fake, &signer.key(), "not \"collie-desktop 0.2.0\"");
}

#[test]
fn a_download_from_elsewhere_is_refused() {
    let signer = Signer::new();
    let mut fake = release(&signer, "0.2.0", honest("0.2.0"));
    let page = format!("{RELEASES}?per_page=100&page=1");
    let listing = String::from_utf8(fake.files[&page].clone())
        .unwrap()
        .replace(
            &format!("{DOWNLOADS}collie-v0.2.0/collied-"),
            "https://example.com/collied-",
        );
    fake.files.insert(page, listing.into_bytes());
    refused(&fake, &signer.key(), "offered from elsewhere");
}

#[test]
fn a_collied_that_does_not_start_puts_the_old_programs_back() {
    let signer = Signer::new();
    let fake = release(&signer, "0.2.0", honest("0.2.0"));
    *fake.restarts.borrow_mut() = vec![Err("exited at once".to_owned()), Ok(Some(joined()))];
    let dir = installed();
    let error = update::update(&fake, dir.path(), OURS, PLATFORM, &signer.key()).unwrap_err();
    assert!(error.contains("the old programs are back"), "{error}");
    let now = files(dir.path());
    for program in PROGRAMS {
        assert_eq!(now[&exe(program)], format!("{program} 0.1.0\n"));
    }
    assert_eq!(now.len(), 4, "{now:?}");
}

#[test]
fn a_collied_that_stops_for_stale_stores_keeps_the_new_programs() {
    let signer = Signer::new();
    let fake = release(&signer, "0.2.0", honest("0.2.0"));
    let stale = Back::Stopped(Why::StaleStores { stores: 3 });
    *fake.restarts.borrow_mut() = vec![Ok(Some(stale.clone()))];
    let dir = installed();
    let done = update::update(&fake, dir.path(), OURS, PLATFORM, &signer.key()).unwrap();
    assert_eq!(
        done,
        Updated::Installed {
            from: OURS,
            to: Version(0, 2, 0),
            restarted: Some(stale)
        }
    );
    // The new reset-store is in place to delete what the old build wrote.
    let now = files(dir.path());
    for program in PROGRAMS {
        assert_eq!(now[&exe(program)], format!("{program} 0.2.0\n"));
    }
}

#[test]
fn a_collied_that_stops_for_anything_else_puts_the_old_programs_back() {
    let signer = Signer::new();
    let fake = release(&signer, "0.2.0", honest("0.2.0"));
    *fake.restarts.borrow_mut() = vec![
        Ok(Some(Back::Stopped(Why::Failed {
            message: "collie.toml: unknown key".to_owned(),
        }))),
        Ok(Some(joined())),
    ];
    let dir = installed();
    let error = update::update(&fake, dir.path(), OURS, PLATFORM, &signer.key()).unwrap_err();
    assert!(error.contains("unknown key"), "{error}");
    assert!(error.contains("the old programs are back"), "{error}");
    for program in PROGRAMS {
        assert_eq!(
            files(dir.path())[&exe(program)],
            format!("{program} 0.1.0\n")
        );
    }
}

#[test]
fn versions_and_sums_are_read_strictly() {
    assert_eq!(Version::parse("1.20.3"), Some(Version(1, 20, 3)));
    for bad in [
        "1.2", "1.2.3.4", "01.2.3", "1.-2.3", "1.2.x", "", "1..3", "+1.2.3",
    ] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
    assert!(Version(0, 10, 0) > Version(0, 9, 9));
    assert_eq!(Version::ours().to_string(), env!("CARGO_PKG_VERSION"));

    let digest = "a".repeat(64);
    assert_eq!(
        digests(&format!(
            "{digest}  collied-linux-x86_64\n{digest} *collie.exe\n"
        ))
        .unwrap()
        .len(),
        2
    );
    for bad in [
        format!("{digest} collied"),
        format!("{}  collied", "A".repeat(64)),
        format!("{}  collied", "a".repeat(63)),
        format!("{digest}  ../collied"),
        format!("{digest}  x\n{digest}  x"),
    ] {
        assert!(digests(&bad).is_err(), "{bad}");
    }
    assert_eq!(
        newest(&serde_json::json!({"message": "rate limited"})),
        None
    );
}

#[test]
fn a_directory_with_collie_alone_gets_every_program() {
    let signer = Signer::new();
    let fake = release(&signer, "0.1.0", honest("0.1.0"));
    let dir = tempfile::tempdir().unwrap();
    // The download, still named for its platform.
    std::fs::write(dir.path().join("collie-linux-x86_64"), "collie 0.1.0\n").unwrap();
    let done = update::update(&fake, dir.path(), OURS, PLATFORM, &signer.key()).unwrap();
    assert_eq!(
        done,
        Updated::Installed {
            from: OURS,
            to: OURS,
            restarted: Some(joined())
        }
    );
    let now = files(dir.path());
    for program in PROGRAMS {
        assert_eq!(now[&exe(program)], format!("{program} 0.1.0\n"));
    }
    // Complete now: the same release again changes nothing.
    assert_eq!(
        update::update(&fake, dir.path(), OURS, PLATFORM, &signer.key()),
        Ok(Updated::Current(OURS))
    );
}

/// A signature exactly as the release workflow makes it: `openssl pkeyutl
/// -sign -rawin`, base64 with a newline.
#[test]
fn a_signature_made_by_the_release_workflow_verifies() {
    let key: [u8; 32] = [
        0x8d, 0x38, 0x37, 0x2e, 0xfc, 0x01, 0x9d, 0x85, 0x0f, 0x7d, 0xef, 0x6a, 0xa0, 0x68, 0xe8,
        0x05, 0xc2, 0x63, 0xd3, 0xbd, 0xce, 0x06, 0x13, 0x6c, 0x01, 0x52, 0xd5, 0xec, 0x7e, 0xc0,
        0xc2, 0xf8,
    ];
    // Signed as it was written: the names are only bytes here.
    let sums = "0263829989b6fd954f72baaf2fc64bc2e2f01d692d4de72986ea808f6e99813f  cockpit-0.1.0.apk\n87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7  cockpitd-linux-x86_64\n";
    let signature = b"Ml8fiqNgVz1t+aOa/LQFxFC3RJVOmpRgvZO7Vbc0DJh7urRNbXlI3xm/4EUdTUzS2XsXCgg/glGnXnc2Fos1Cw==\n";
    assert_eq!(update::verify(sums.as_bytes(), signature, &key), Ok(()));
    let changed = sums.replacen('0', "1", 1);
    assert!(update::verify(changed.as_bytes(), signature, &key).is_err());
}

fn joined() -> Back {
    Back::Running(Network::Joined {
        name: "desk".to_owned(),
        addrs: Vec::new(),
    })
}
