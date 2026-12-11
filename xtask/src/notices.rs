//! The licences of the Rust code in the Android app: every crate
//! `mobile-ffi` links for Android, with its licence, its repository and the
//! licence and notice texts it ships (Apache-2.0 asks for NOTICE files to be
//! passed on). A crate that ships no text is listed by its licence and
//! repository only: no text is made up for it, unless the workspace holds
//! its upstream text ([`SUPPLIED`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use cargo_metadata::{Metadata, MetadataCommand};

/// Licence texts the workspace holds for crates that ship none: the
/// crate, and the file, from the repository's root, with its upstream text.
const SUPPLIED: &[(&str, &str)] = &[(
    "tree-sitter-dockerfile-updated",
    "crates/code-highlight/queries/LICENSE-dockerfile",
)];

/// A crate the app links.
#[derive(Debug)]
pub(crate) struct Linked {
    pub name: String,
    pub version: String,
    pub license: Option<String>,
    pub repository: Option<String>,
    /// Indices into the texts.
    pub texts: Vec<usize>,
}

/// The crates `package` links for `targets`, workspace crates left out
/// (they are the app's own), and the texts they ship, each once.
pub(crate) fn linked(
    root: &Path,
    package: &str,
    targets: &[&str],
) -> Result<(Vec<Linked>, Vec<String>), String> {
    // What is linked, as cargo resolves `package` alone for each target:
    // normal dependencies only (build and dev dependencies never reach the
    // app), proc-macros left out (they run in the compiler, not the app),
    // and the features `package` asks for, not the whole workspace's.
    let mut wanted: HashSet<(String, String)> = HashSet::new();
    for target in targets {
        let out = Command::new(env!("CARGO"))
            .current_dir(root)
            .args([
                "tree",
                "--locked",
                "--quiet",
                "--package",
                package,
                "--target",
                target,
            ])
            .args([
                "--edges",
                "normal,no-proc-macro",
                "--prefix",
                "none",
                "--format",
                "{p}",
            ])
            .output()
            .map_err(|e| format!("cannot run cargo tree: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "cargo tree: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut words = line.split_whitespace();
            if let (Some(name), Some(version)) = (words.next(), words.next()) {
                wanted.insert((name.to_owned(), version.trim_start_matches('v').to_owned()));
            }
        }
    }
    let metadata = MetadataCommand::new()
        .current_dir(root)
        .exec()
        .map_err(|e| format!("cargo metadata: {e}"))?;
    Ok(from(&metadata, &wanted, root))
}

fn from(
    metadata: &Metadata,
    wanted: &HashSet<(String, String)>,
    root: &Path,
) -> (Vec<Linked>, Vec<String>) {
    let ours: HashSet<_> = metadata.workspace_members.iter().collect();
    let mut texts: Vec<String> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut linked: BTreeMap<(String, String), Linked> = BTreeMap::new();
    let shipping = metadata.packages.iter().filter(|p| {
        !ours.contains(&p.id) && wanted.contains(&(p.name.to_string(), p.version.to_string()))
    });
    for package in shipping {
        let dir = package
            .manifest_path
            .parent()
            .expect("a manifest is in a directory");
        let named = package
            .license_file
            .as_ref()
            .map(|f| dir.join(f).into_std_path_buf());
        let mut ids = Vec::new();
        let mut found = shipped(dir.as_std_path(), named);
        if found.is_empty() {
            found = SUPPLIED
                .iter()
                .filter(|(name, _)| *name == package.name.as_str())
                .filter_map(|(_, file)| fs::read_to_string(root.join(file)).ok())
                .map(|t| t.trim().to_owned())
                .collect();
        }
        for text in found {
            let next = texts.len();
            let at = *index.entry(text.clone()).or_insert(next);
            if at == next {
                texts.push(text);
            }
            if !ids.contains(&at) {
                ids.push(at);
            }
        }
        linked.insert(
            (package.name.to_string(), package.version.to_string()),
            Linked {
                name: package.name.to_string(),
                version: package.version.to_string(),
                license: package.license.clone(),
                repository: package.repository.clone(),
                texts: ids,
            },
        );
    }
    (linked.into_values().collect(), texts)
}

/// The licence and notice texts a crate's directory holds, in name order.
fn shipped(dir: &Path, named: Option<std::path::PathBuf>) -> Vec<String> {
    let mut files: Vec<std::path::PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_uppercase();
            ["LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"]
                .iter()
                .any(|k| name.starts_with(k))
        })
        .collect();
    if let Some(named) = named.filter(|n| n.is_file() && !files.contains(n)) {
        files.push(named);
    }
    files.sort();
    files
        .into_iter()
        .filter_map(|f| fs::read_to_string(f).ok())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The crates and texts as the app reads them.
pub(crate) fn json(linked: &[Linked], texts: &[String]) -> String {
    let crates: Vec<serde_json::Value> = linked
        .iter()
        .map(|c| {
            serde_json::json!({
                "name": c.name,
                "version": c.version,
                "license": c.license,
                "repository": c.repository,
                "texts": c.texts,
            })
        })
        .collect();
    serde_json::json!({ "crates": crates, "texts": texts }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_links_its_runtime_crates_and_none_of_its_tools() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let (linked, texts) = linked(
            root,
            "mobile-ffi",
            &["aarch64-linux-android", "x86_64-linux-android"],
        )
        .unwrap();
        let names: HashSet<&str> = linked.iter().map(|c| c.name.as_str()).collect();
        for runtime in [
            "tokio",
            "tree-sitter",
            "tree-sitter-kotlin-ng",
            "uniffi",
            "blake3",
        ] {
            assert!(names.contains(runtime), "{runtime} is linked");
        }
        // Build dependencies, proc-macros, xtask's uniffi features and the
        // workspace's own crates are not.
        for not in [
            "cc",
            "syn",
            "uniffi_macros",
            "uniffi_bindgen",
            "mobile-ffi",
            "code-highlight",
        ] {
            assert!(!names.contains(not), "{not} is not");
        }
        // Each crate names its licence or ships its text.
        for c in &linked {
            assert!(
                c.license.is_some() || !c.texts.is_empty(),
                "{} says nothing",
                c.name
            );
            assert!(c.texts.iter().all(|&t| t < texts.len()));
        }
        // A text the workspace supplies for a crate that ships none.
        let dockerfile = linked
            .iter()
            .find(|c| c.name == "tree-sitter-dockerfile-updated")
            .unwrap();
        assert!(texts[dockerfile.texts[0]].contains("Camden Cheek"));
        // Texts are shared, not repeated.
        assert!(texts.len() < linked.iter().map(|c| c.texts.len()).sum());
        let parsed: serde_json::Value = serde_json::from_str(&json(&linked, &texts)).unwrap();
        assert_eq!(parsed["crates"].as_array().unwrap().len(), linked.len());
    }
}
