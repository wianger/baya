//! A prompt as written into the blocks the session logs and the agent is
//! sent (polish G-4). Each mention becomes, in its place, the file's text
//! when the agent takes embedded context and the file is small text (its
//! contents as they were when the prompt was taken, so a queued prompt
//! keeps what it was sent with), or a link the agent may follow. Each file
//! is embedded once however often it is mentioned. Attachments the agent
//! cannot take, and mentions of what is not there, refuse the prompt
//! rather than vanish from it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use core_schema::event::{
    Block, BlockContent, PromptSupport, Resource, ResourceBody, ResourceLink,
};
use core_schema::ids::BlockId;
use core_schema::prompt::{FileRef, Part};
use host_files::Kind;

/// The most of one file embedded in a prompt.
pub const EMBED_FILE: u64 = 32 * 1024;
/// The most embedded in one prompt, all files together.
pub const EMBED_PROMPT: u64 = 128 * 1024;

/// `parts` as blocks, numbered from 0. `support` is what the agent said it
/// takes, if it has said yet; until it has, mentions are links and
/// attachments are sent as they are.
///
/// # Errors
/// Why the prompt cannot be sent as written.
pub fn blocks(
    parts: Vec<Part>,
    roots: &[PathBuf],
    support: Option<PromptSupport>,
) -> Result<Vec<Block>, String> {
    let mut resolver = Resolver {
        roots,
        embed: support.is_some_and(|s| s.embedded),
        left: EMBED_PROMPT,
        embedded: HashSet::new(),
    };
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        let content = match part {
            Part::Block(content) => {
                if let Some(support) = support {
                    taken(&content, support)?;
                }
                content
            }
            Part::Mention(file) => resolver.resolve(&file)?,
        };
        out.push(content);
    }
    Ok(out
        .into_iter()
        .zip(0..)
        .map(|(content, id)| Block {
            id: BlockId(id),
            content,
        })
        .collect())
}

/// Whether an agent that takes `support` takes `content`.
fn taken(content: &BlockContent, support: PromptSupport) -> Result<(), String> {
    match content {
        BlockContent::Image(_) if !support.image => {
            Err("This agent does not take images".to_owned())
        }
        BlockContent::Audio(_) if !support.audio => {
            Err("This agent does not take audio".to_owned())
        }
        BlockContent::Resource(_) if !support.embedded => {
            Err("This agent does not take attached files".to_owned())
        }
        _ => Ok(()),
    }
}

struct Resolver<'a> {
    roots: &'a [PathBuf],
    embed: bool,
    /// What may still be embedded in this prompt.
    left: u64,
    embedded: HashSet<PathBuf>,
}

impl Resolver<'_> {
    fn resolve(&mut self, file: &FileRef) -> Result<BlockContent, String> {
        let shown = file.shown();
        let (path, name) = match file {
            FileRef::Workspace { root, path } => {
                let base = self
                    .roots
                    .get(usize::from(*root))
                    .ok_or_else(|| format!("{shown}: the session has no root {root}"))?;
                let full = host_files::inside(base, path)
                    .ok_or_else(|| format!("{shown} is outside the session's folder"))?;
                (full, path.trim_matches('/').to_owned())
            }
            FileRef::Absolute(path) => {
                let full = PathBuf::from(path);
                if !full.is_absolute() {
                    return Err(format!("{shown} is not an absolute path"));
                }
                (full, path.clone())
            }
        };
        let kind = host_files::kind(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{shown} is not on the host"),
            _ => format!("{shown}: {e}"),
        })?;
        let uri = host_files::file_uri(&path);
        match kind {
            Kind::Other => Err(format!("{shown} is not a file or a folder")),
            Kind::Dir => Ok(link(uri, name, None)),
            Kind::File { size } => {
                if let Some(text) = self.embeddable(&path, size)? {
                    return Ok(BlockContent::Resource(Resource {
                        uri,
                        mime: host_files::mime_of(&name).map(str::to_owned),
                        name: Some(name),
                        body: ResourceBody::Text(text),
                    }));
                }
                Ok(link(uri, name, Some(size)))
            }
        }
    }

    /// The file's text if it goes into the prompt: small enough, text, and
    /// not embedded already.
    fn embeddable(&mut self, path: &Path, size: u64) -> Result<Option<String>, String> {
        if !self.embed || size > EMBED_FILE || size > self.left || self.embedded.contains(path) {
            return Ok(None);
        }
        let Some(text) = host_files::small_text(path, EMBED_FILE.min(self.left))
            .map_err(|e| format!("{}: {e}", path.display()))?
        else {
            return Ok(None);
        };
        self.left -= text.len() as u64;
        self.embedded.insert(path.to_path_buf());
        Ok(Some(text))
    }
}

fn link(uri: String, name: String, size: Option<u64>) -> BlockContent {
    BlockContent::ResourceLink(ResourceLink {
        mime: host_files::mime_of(&name).map(str::to_owned),
        uri,
        name,
        title: None,
        description: None,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: PromptSupport = PromptSupport {
        image: true,
        audio: true,
        embedded: true,
    };

    fn text(t: &str) -> Part {
        Part::Block(BlockContent::Text(t.to_owned()))
    }

    fn mention(path: &str) -> Part {
        Part::Mention(FileRef::Workspace {
            root: 0,
            path: path.to_owned(),
        })
    }

    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(dir.path().join("big.txt"), "x".repeat(40 * 1024)).unwrap();
        dir
    }

    #[test]
    fn mentions_stay_in_place_embedded_once_or_linked() {
        let dir = workspace();
        let roots = [dir.path().to_path_buf()];
        let got = blocks(
            vec![
                text("compare "),
                mention("src/a.rs"),
                text(" with "),
                mention("big.txt"),
                text(" and again "),
                mention("src/a.rs"),
                text(" in "),
                mention("src"),
            ],
            &roots,
            Some(ALL),
        )
        .unwrap();
        let ids: Vec<u32> = got.iter().map(|b| b.id.0).collect();
        assert_eq!(ids, (0..8).collect::<Vec<_>>());
        match &got[1].content {
            BlockContent::Resource(r) => {
                assert_eq!(r.name.as_deref(), Some("src/a.rs"));
                assert_eq!(r.body, ResourceBody::Text("fn a() {}\n".to_owned()));
                assert!(r.uri.starts_with("file://") && r.uri.ends_with("/src/a.rs"));
            }
            other => panic!("{other:?}"),
        }
        // Too big for the prompt: a link, with its size.
        assert!(matches!(&got[3].content,
            BlockContent::ResourceLink(l) if l.name == "big.txt" && l.size == Some(40 * 1024)));
        // The same file a second time: a link to what is embedded above.
        assert!(matches!(&got[5].content, BlockContent::ResourceLink(l) if l.name == "src/a.rs"));
        assert!(matches!(&got[7].content,
            BlockContent::ResourceLink(l) if l.name == "src" && l.size.is_none()));
    }

    #[test]
    fn without_embedded_context_every_mention_is_a_link() {
        let dir = workspace();
        let roots = [dir.path().to_path_buf()];
        let support = PromptSupport::default();
        let got = blocks(vec![mention("src/a.rs")], &roots, Some(support)).unwrap();
        assert!(matches!(&got[0].content, BlockContent::ResourceLink(_)));
        let unknown = blocks(vec![mention("src/a.rs")], &roots, None).unwrap();
        assert!(matches!(&unknown[0].content, BlockContent::ResourceLink(_)));
    }

    #[test]
    fn what_cannot_be_sent_refuses_the_prompt() {
        let dir = workspace();
        let roots = [dir.path().to_path_buf()];
        let missing = blocks(vec![mention("gone.rs")], &roots, Some(ALL)).unwrap_err();
        assert_eq!(missing, "@gone.rs is not on the host");
        let out = blocks(vec![mention("../x")], &roots, Some(ALL)).unwrap_err();
        assert!(out.contains("outside"), "{out}");
        let root = Part::Mention(FileRef::Workspace {
            root: 3,
            path: "a".to_owned(),
        });
        assert!(blocks(vec![root], &roots, Some(ALL)).is_err());
        let relative = Part::Mention(FileRef::Absolute("a/b".to_owned()));
        assert!(blocks(vec![relative], &roots, Some(ALL)).is_err());
        let image = Part::Block(BlockContent::Image(core_schema::event::ImageRef {
            blob: core_schema::ids::BlobHash([1; 32]),
            size: 1,
            mime: "image/png".to_owned(),
            pixels: None,
            uri: None,
        }));
        let refused = blocks(vec![image], &roots, Some(PromptSupport::default())).unwrap_err();
        assert_eq!(refused, "This agent does not take images");
    }
}
