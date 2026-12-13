//! `cargo xtask check-layers`: the dependency gate from design §P2.
//!
//! The rules run on a small [`Graph`] model so they can be tested without
//! cargo; [`Graph::from_metadata`] builds that model from `cargo metadata`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use cargo_metadata::{DependencyKind, Metadata};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Layer {
    /// Pure model: `core-schema`, `core-reducer`.
    L0,
    /// Port traits: `core-ports`.
    L1,
    /// Adapters.
    L2,
    /// Processes.
    L3,
    /// In-memory port implementations, fake agent, end-to-end tests.
    Testkit,
    /// `xtask`.
    Tooling,
}

impl Layer {
    pub(crate) fn of(package: &str) -> Option<Self> {
        Some(match package {
            "core-schema" | "core-reducer" => Self::L0,
            "core-ports" => Self::L1,
            "store-sqlite" | "net-tailscale" | "term-herdr" | "term-vt" | "term-render"
            | "screen-sunshine" | "ipc-local" | "vcs" | "collie-config" | "code-highlight"
            | "host-files" => Self::L2,
            "acp-worker" | "collied" | "collie-cli" | "collie-launch" | "desktop-tui"
            | "mobile-ffi" => Self::L3,
            "testkit" => Self::Testkit,
            "xtask" => Self::Tooling,
            _ => return None,
        })
    }
}

/// External crates an L0 crate may depend on directly.
const L0_EXTERNAL: &[&str] = &["serde", "postcard", "postcard-schema", "thiserror"];
/// External crates an L1 crate may add on top of [`L0_EXTERNAL`].
const L1_EXTERNAL: &[&str] = &["futures"];
/// External crates that may appear as a direct dependency of exactly one
/// workspace crate.
const RESTRICTED: &[(&str, &str)] = &[
    ("agent-client-protocol", "acp-worker"),
    ("libghostty-vt", "term-vt"),
    ("libghostty-vt-sys", "term-vt"),
    // Drawing: the GPU, glyph raster and shaping stay inside term-render.
    ("wgpu", "term-render"),
    ("vello_cpu", "term-render"),
    ("glifo", "term-render"),
    ("harfrust", "term-render"),
    // Parsing for highlighting stays inside code-highlight.
    ("tree-sitter", "code-highlight"),
];
/// Crates that must never be reachable from L0 or L1 through normal or build
/// dependencies: runtimes, I/O, storage, entropy.
const PURE_FORBIDDEN: &[&str] = &[
    "tokio",
    "async-std",
    "smol",
    "mio",
    "socket2",
    "rusqlite",
    "libsqlite3-sys",
    "getrandom",
];
/// Crate families that must not appear anywhere in the resolved graph, dev
/// dependencies included (design revision 7: the network is the Tailnet,
/// with plain TCP per channel). A family is the name itself and every
/// `<name>-*` crate.
const BANNED: &[&str] = &["iroh", "quinn", "noq", "yamux"];

fn banned_family(name: &str) -> Option<&'static str> {
    BANNED.iter().copied().find(|family| {
        name == *family
            || name
                .strip_prefix(family)
                .is_some_and(|rest| rest.starts_with('-'))
    })
}

/// Words an L0 or L1 source file must not contain: the pure model and the
/// ports know nothing of the network that carries them (design revision 7).
const NETWORK_WORDS: &[&str] = &["tailscale", "tailnet", "stablenode", "whois", "derp"];

/// The first [`NETWORK_WORDS`] entry `text` contains, ignoring case.
pub(crate) fn network_word(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    NETWORK_WORDS.iter().copied().find(|w| lower.contains(w))
}

/// Every L0 and L1 source file that mentions a [`NETWORK_WORDS`] entry.
pub(crate) fn network_mentions(metadata: &Metadata) -> Result<Vec<Violation>, String> {
    let members: BTreeSet<_> = metadata.workspace_members.iter().collect();
    let mut out = Vec::new();
    for package in metadata.packages.iter().filter(|p| members.contains(&p.id)) {
        if !matches!(Layer::of(&package.name), Some(Layer::L0 | Layer::L1)) {
            continue;
        }
        let dir = package
            .manifest_path
            .parent()
            .ok_or("a manifest without a directory")?;
        let mut stack = vec![dir.as_std_path().to_path_buf()];
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "target") {
                    continue;
                }
                let entries =
                    std::fs::read_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                for entry in entries {
                    stack.push(entry.map_err(|e| e.to_string())?.path());
                }
            } else if path.extension().is_some_and(|e| e == "rs" || e == "toml") {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                if let Some(word) = network_word(&text) {
                    out.push(Violation {
                        package: package.name.to_string(),
                        message: format!(
                            "{} mentions `{word}`: L0 and L1 must not know the network",
                            path.strip_prefix(dir.as_std_path())
                                .unwrap_or(&path)
                                .display()
                        ),
                    });
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Normal,
    Build,
    Dev,
}

#[derive(Clone, Debug)]
pub(crate) struct Dep {
    pub(crate) name: String,
    pub(crate) kind: Kind,
    pub(crate) workspace: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Graph {
    /// Workspace crates and the dependencies their manifests declare.
    pub(crate) members: BTreeMap<String, Vec<Dep>>,
    /// Every crate reachable from each workspace crate through normal and
    /// build edges of the resolved graph.
    pub(crate) closure: BTreeMap<String, BTreeSet<String>>,
    /// Every crate in the resolved graph, through edges of any kind.
    pub(crate) resolved: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Violation {
    pub(crate) package: String,
    pub(crate) message: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.package, self.message)
    }
}

impl Graph {
    pub(crate) fn from_metadata(metadata: &Metadata) -> Result<Self, String> {
        let members: BTreeSet<_> = metadata.workspace_members.iter().collect();
        // A path dependency outside the workspace (a vendored crate) is
        // external like any other.
        let member_names: BTreeSet<&str> = metadata
            .packages
            .iter()
            .filter(|p| members.contains(&p.id))
            .map(|p| p.name.as_str())
            .collect();
        let mut graph = Self::default();
        for package in metadata.packages.iter().filter(|p| members.contains(&p.id)) {
            let deps = package
                .dependencies
                .iter()
                .map(|d| Dep {
                    name: d.name.clone(),
                    kind: match d.kind {
                        DependencyKind::Development => Kind::Dev,
                        DependencyKind::Build => Kind::Build,
                        _ => Kind::Normal,
                    },
                    workspace: d.path.is_some() && member_names.contains(d.name.as_str()),
                })
                .collect();
            graph.members.insert(package.name.to_string(), deps);
        }

        let resolve = metadata
            .resolve
            .as_ref()
            .ok_or("cargo metadata returned no resolve graph")?;
        let names: BTreeMap<_, _> = metadata
            .packages
            .iter()
            .map(|p| (&p.id, p.name.to_string()))
            .collect();
        graph.resolved = resolve
            .nodes
            .iter()
            .map(|node| names[&node.id].clone())
            .collect();
        let edges: BTreeMap<_, Vec<_>> = resolve
            .nodes
            .iter()
            .map(|node| {
                let next = node
                    .deps
                    .iter()
                    .filter(|d| {
                        d.dep_kinds
                            .iter()
                            .any(|k| k.kind != DependencyKind::Development)
                    })
                    .map(|d| &d.pkg)
                    .collect();
                (&node.id, next)
            })
            .collect();
        for id in &metadata.workspace_members {
            let mut seen = BTreeSet::new();
            let mut stack = vec![id];
            while let Some(current) = stack.pop() {
                for next in edges.get(current).into_iter().flatten() {
                    if seen.insert(*next) {
                        stack.push(next);
                    }
                }
            }
            graph.closure.insert(
                names[id].clone(),
                seen.into_iter().map(|id| names[id].clone()).collect(),
            );
        }
        Ok(graph)
    }

    pub(crate) fn check(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        let mut report = |package: &str, message: String| {
            out.push(Violation {
                package: package.to_owned(),
                message,
            });
        };

        for (package, deps) in &self.members {
            let Some(layer) = Layer::of(package) else {
                report(
                    package,
                    "is not assigned to a layer in xtask/src/layers.rs".to_owned(),
                );
                continue;
            };
            for dep in deps {
                if dep.workspace {
                    if let Err(why) = workspace_edge(package, layer, dep) {
                        report(
                            package,
                            format!("{} dependency on `{}`: {why}", dep.kind, dep.name),
                        );
                    }
                } else if let Err(why) = external_edge(package, layer, dep) {
                    report(
                        package,
                        format!("{} dependency on `{}`: {why}", dep.kind, dep.name),
                    );
                }
            }
            if matches!(layer, Layer::L0 | Layer::L1) {
                for forbidden in PURE_FORBIDDEN {
                    if self
                        .closure
                        .get(package)
                        .is_some_and(|c| c.contains(*forbidden))
                    {
                        report(
                            package,
                            format!("reaches `{forbidden}`, which {layer:?} must not depend on"),
                        );
                    }
                }
            }
        }
        for name in &self.resolved {
            if let Some(family) = banned_family(name) {
                report(
                    "workspace",
                    format!("resolves `{name}`: the `{family}` family is banned everywhere"),
                );
            }
        }
        out.sort();
        out
    }
}

fn workspace_edge(package: &str, layer: Layer, dep: &Dep) -> Result<(), String> {
    let Some(target) = Layer::of(&dep.name) else {
        return Err("target is not assigned to a layer".to_owned());
    };
    if target == Layer::Tooling {
        return Err("xtask is tooling and never a dependency".to_owned());
    }
    if layer == Layer::Tooling {
        return Err("xtask must not depend on workspace crates".to_owned());
    }
    if dep.kind == Kind::Dev && (target == Layer::Testkit || layer == Layer::Testkit) {
        // testkit is the only crate allowed to cross layers, and only in tests.
        return if dep.name == package {
            Err("self dependency".to_owned())
        } else {
            Ok(())
        };
    }
    let allowed = match (layer, target) {
        (_, Layer::Testkit) => return Err("testkit may only be a dev-dependency".to_owned()),
        (Layer::L0, Layer::L0) => package == "core-reducer" && dep.name == "core-schema",
        (Layer::L1 | Layer::Testkit, Layer::L0) | (Layer::Testkit, Layer::L1) => true,
        (Layer::L2 | Layer::L3, target) => target < layer,
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(format!("{layer:?} must not depend on {target:?}"))
    }
}

fn external_edge(package: &str, layer: Layer, dep: &Dep) -> Result<(), String> {
    if let Some((_, owner)) = RESTRICTED.iter().find(|(name, _)| *name == dep.name)
        && package != *owner
    {
        return Err(format!("only `{owner}` may depend on it"));
    }
    if dep.kind == Kind::Dev {
        return Ok(());
    }
    let allowed: &[&[&str]] = match layer {
        Layer::L0 => &[L0_EXTERNAL],
        Layer::L1 => &[L0_EXTERNAL, L1_EXTERNAL],
        _ => return Ok(()),
    };
    if allowed.iter().any(|set| set.contains(&dep.name.as_str())) {
        Ok(())
    } else {
        Err(format!(
            "{layer:?} may only use {}",
            allowed.concat().join(", ")
        ))
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Normal => "normal",
            Self::Build => "build",
            Self::Dev => "dev",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(edges: &[(&str, &str, Kind)]) -> Graph {
        let mut graph = Graph::default();
        for name in [
            "core-schema",
            "core-reducer",
            "core-ports",
            "store-sqlite",
            "net-tailscale",
            "term-vt",
            "acp-worker",
            "collied",
            "testkit",
            "xtask",
        ] {
            graph.members.insert(name.to_owned(), Vec::new());
            graph.closure.insert(name.to_owned(), BTreeSet::new());
        }
        for (from, to, kind) in edges {
            let workspace = Layer::of(to).is_some();
            graph.members.get_mut(*from).unwrap().push(Dep {
                name: (*to).to_owned(),
                kind: *kind,
                workspace,
            });
            if *kind != Kind::Dev {
                graph
                    .closure
                    .get_mut(*from)
                    .unwrap()
                    .insert((*to).to_owned());
            }
        }
        graph
    }

    fn messages(edges: &[(&str, &str, Kind)]) -> Vec<String> {
        graph(edges)
            .check()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn the_designed_graph_passes() {
        let ok = [
            ("core-reducer", "core-schema", Kind::Normal),
            ("core-reducer", "serde", Kind::Normal),
            ("core-reducer", "proptest", Kind::Dev),
            ("core-ports", "core-schema", Kind::Normal),
            ("core-ports", "futures", Kind::Normal),
            ("store-sqlite", "core-ports", Kind::Normal),
            ("store-sqlite", "rusqlite", Kind::Normal),
            ("store-sqlite", "testkit", Kind::Dev),
            ("term-vt", "libghostty-vt", Kind::Normal),
            ("acp-worker", "agent-client-protocol", Kind::Normal),
            ("acp-worker", "store-sqlite", Kind::Normal),
            ("collied", "net-tailscale", Kind::Normal),
            ("collied", "term-vt", Kind::Normal),
            ("testkit", "core-ports", Kind::Normal),
            ("testkit", "collied", Kind::Dev),
            ("testkit", "acp-worker", Kind::Dev),
        ];
        assert_eq!(messages(&ok), Vec::<String>::new());
    }

    #[test]
    fn upward_and_sideways_edges_fail() {
        assert_eq!(
            messages(&[
                ("core-schema", "core-reducer", Kind::Normal),
                ("core-ports", "store-sqlite", Kind::Normal),
                ("store-sqlite", "net-tailscale", Kind::Normal),
                ("collied", "acp-worker", Kind::Normal),
                ("store-sqlite", "collied", Kind::Dev),
            ]),
            [
                "collied: normal dependency on `acp-worker`: L3 must not depend on L3",
                "core-ports: normal dependency on `store-sqlite`: L1 must not depend on L2",
                "core-schema: normal dependency on `core-reducer`: L0 must not depend on L0",
                "store-sqlite: dev dependency on `collied`: L2 must not depend on L3",
                "store-sqlite: normal dependency on `net-tailscale`: L2 must not depend on L2",
            ]
        );
    }

    #[test]
    fn testkit_is_dev_only_and_pure() {
        assert_eq!(
            messages(&[
                ("collied", "testkit", Kind::Normal),
                ("testkit", "store-sqlite", Kind::Normal),
                ("collied", "xtask", Kind::Dev),
            ]),
            [
                "collied: dev dependency on `xtask`: xtask is tooling and never a dependency",
                "collied: normal dependency on `testkit`: testkit may only be a dev-dependency",
                "testkit: normal dependency on `store-sqlite`: Testkit must not depend on L2",
            ]
        );
    }

    #[test]
    fn pure_layers_use_only_whitelisted_crates() {
        assert_eq!(
            messages(&[
                ("core-schema", "tokio", Kind::Normal),
                ("core-ports", "futures", Kind::Normal)
            ]),
            [
                "core-schema: normal dependency on `tokio`: L0 may only use serde, postcard, postcard-schema, thiserror",
                "core-schema: reaches `tokio`, which L0 must not depend on",
            ]
        );
    }

    #[test]
    fn pure_layers_reject_forbidden_crates_reached_transitively() {
        let mut g = graph(&[("core-ports", "futures", Kind::Normal)]);
        g.closure
            .get_mut("core-ports")
            .unwrap()
            .insert("getrandom".to_owned());
        assert_eq!(
            g.check()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["core-ports: reaches `getrandom`, which L1 must not depend on"]
        );
    }

    #[test]
    fn restricted_crates_have_one_owner() {
        assert_eq!(
            messages(&[
                ("collied", "agent-client-protocol", Kind::Normal),
                ("testkit", "libghostty-vt", Kind::Dev),
            ]),
            [
                "collied: normal dependency on `agent-client-protocol`: only `acp-worker` may depend on it",
                "testkit: dev dependency on `libghostty-vt`: only `term-vt` may depend on it",
            ]
        );
    }

    #[test]
    fn banned_families_fail_wherever_they_resolve() {
        let mut g = graph(&[]);
        for name in [
            "iroh-relay",
            "noq-proto",
            "quinn",
            "yamux",
            "irohx",
            "noqueue",
        ] {
            g.resolved.insert(name.to_owned());
        }
        assert_eq!(
            g.check()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [
                "workspace: resolves `iroh-relay`: the `iroh` family is banned everywhere",
                "workspace: resolves `noq-proto`: the `noq` family is banned everywhere",
                "workspace: resolves `quinn`: the `quinn` family is banned everywhere",
                "workspace: resolves `yamux`: the `yamux` family is banned everywhere",
            ]
        );
    }

    #[test]
    fn network_words_are_found_in_any_case() {
        assert_eq!(network_word("use tailscale::WhoIs;"), Some("tailscale"));
        assert_eq!(network_word("// a StableNodeID"), Some("stablenode"));
        assert_eq!(network_word("over DERP"), Some("derp"));
        assert_eq!(network_word("pub struct DeviceId(String);"), None);
    }

    #[test]
    fn unknown_workspace_crates_fail() {
        let mut g = graph(&[]);
        g.members.insert("stray".to_owned(), Vec::new());
        assert_eq!(
            g.check()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["stray: is not assigned to a layer in xtask/src/layers.rs"]
        );
    }
}
