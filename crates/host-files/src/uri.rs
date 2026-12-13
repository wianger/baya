//! `file:` URIs for the host's paths, built where the path is understood:
//! a client never guesses at a drive letter or a share.

use std::fmt::Write as _;
use std::path::Path;

/// The `file:` URI of an absolute `path` on this host.
#[must_use]
pub fn file_uri(path: &Path) -> String {
    uri_of(&path.to_string_lossy(), cfg!(windows))
}

/// The `file:` URI of an absolute path written the way `windows` or Unix
/// writes it: `/a/b c` is `file:///a/b%20c`, `C:\x` is `file:///C:/x` and
/// `\\server\share\p` is `file://server/share/p`.
#[must_use]
pub fn uri_of(path: &str, windows: bool) -> String {
    if !windows {
        return format!("file://{}", encode(path, false));
    }
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if let Some(unc) = path.strip_prefix(r"\\") {
        let unc = unc.replace('\\', "/");
        let (server, rest) = unc.split_once('/').unwrap_or((&unc, ""));
        return format!("file://{}/{}", encode(server, false), encode(rest, false));
    }
    let path = path.replace('\\', "/");
    let drive = path.as_bytes().get(1) == Some(&b':')
        && path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    format!("file:///{}", encode(path.trim_start_matches('/'), drive))
}

/// Percent-encodes everything but unreserved characters and `/`, and the
/// drive's own colon when `drive`.
fn encode(text: &str, drive: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for (at, byte) in text.bytes().enumerate() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/')
            || (drive && at == 1 && byte == b':');
        if keep {
            out.push(char::from(byte));
        } else {
            // Writing to a String cannot fail.
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_paths_keep_their_slashes_and_escape_the_rest() {
        assert_eq!(uri_of("/a/b c/#1?.rs", false), "file:///a/b%20c/%231%3F.rs");
        assert_eq!(uri_of("/tmp/naïve", false), "file:///tmp/na%C3%AFve");
        assert_eq!(uri_of("/x/50%", false), "file:///x/50%25");
    }

    #[test]
    fn windows_drives_and_shares() {
        assert_eq!(
            uri_of(r"C:\code\my app\a.rs", true),
            "file:///C:/code/my%20app/a.rs"
        );
        assert_eq!(uri_of(r"\\?\D:\x", true), "file:///D:/x");
        assert_eq!(
            uri_of(r"\\server\share\p q", true),
            "file://server/share/p%20q"
        );
        // A colon anywhere but the drive's is escaped.
        assert_eq!(uri_of(r"C:\a:b", true), "file:///C:/a%3Ab");
    }
}
