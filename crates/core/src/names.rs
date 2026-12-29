//! Turning untrusted file names from other devices into names that are safe to create on any OS.

use anyhow::{ensure, Result};
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 64;

/// One path component made safe to create on any OS: no separators, no characters Windows
/// forbids (`:` would also let `C:x` escape the folder or name an alternate data stream),
/// no trailing dots or spaces, no reserved device names (`CON`, `NUL`, ...).
fn clean_component(raw: &str) -> Result<String> {
    let forbidden = |c: char| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\');
    let mapped = raw.replace(forbidden, "_");
    let name = mapped.trim().trim_end_matches(['.', ' ']);
    ensure!(!name.is_empty() && !matches!(raw.trim(), "." | ".."), "invalid file name");
    ensure!(name.len() <= 255, "file name too long");
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    Ok(if reserved { format!("_{name}") } else { name.to_string() })
}

/// Reduce an untrusted name to a plain file name: directories are dropped, odd characters replaced.
pub fn sanitize(name: &str) -> Result<String> {
    clean_component(name.rsplit(['/', '\\']).next().unwrap_or(""))
}

/// Split an untrusted relative path (`a/b/c.txt`) into safe components. Any `..` or empty
/// component, or an absolute path, is an error rather than silently repaired.
pub fn sanitize_path(rel: &str) -> Result<Vec<String>> {
    ensure!(!rel.starts_with('/') && !rel.starts_with('\\'), "absolute path");
    let parts: Vec<_> = rel.split('/').collect();
    ensure!(parts.len() <= MAX_DEPTH, "path too deep");
    parts.into_iter().map(clean_component).collect()
}

/// `dir/name`, or `dir/stem (1).ext`, `dir/stem (2).ext`... if it already exists.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    let numbered = (1..).map(|n| format!("{stem} ({n}){ext}"));
    std::iter::once(name.to_string())
        .chain(numbered)
        .map(|n| dir.join(n))
        .find(|p| !p.exists())
        .expect("endless iterator")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_drops_directories() {
        assert_eq!(sanitize("a/b/c.txt").unwrap(), "c.txt");
        assert_eq!(sanitize("..\\..\\win.ini").unwrap(), "win.ini");
        assert_eq!(sanitize("plain.txt").unwrap(), "plain.txt");
    }

    #[test]
    fn sanitize_rejects_nothing_names() {
        for bad in ["", ".", "..", "a/..", "  ", "..."] {
            assert!(sanitize(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn sanitize_defuses_windows_tricks() {
        assert_eq!(sanitize("C:evil.txt").unwrap(), "C_evil.txt"); // drive-relative path
        assert_eq!(sanitize("notes.txt:hidden").unwrap(), "notes.txt_hidden"); // alternate data stream
        assert_eq!(sanitize("con.txt").unwrap(), "_con.txt");
        assert_eq!(sanitize("NUL").unwrap(), "_NUL");
        assert_eq!(sanitize("lpt1").unwrap(), "_lpt1");
        assert_eq!(sanitize("com10.txt").unwrap(), "com10.txt");
        assert_eq!(sanitize("trailing. . ").unwrap(), "trailing");
        assert_eq!(sanitize("a\0b").unwrap(), "a_b");
        assert!(sanitize(&"x".repeat(300)).is_err());
    }

    #[test]
    fn sanitize_path_keeps_structure_and_refuses_escapes() {
        assert_eq!(sanitize_path("a/b/c.txt").unwrap(), ["a", "b", "c.txt"]);
        for bad in ["../x", "a/../x", "/etc/passwd", "\\x", "a//b", "a/./b", "", "a/"] {
            assert!(sanitize_path(bad).is_err(), "{bad:?} should be rejected");
        }
        assert_eq!(sanitize_path("a\\b/c").unwrap(), ["a_b", "c"]);
        assert!(sanitize_path(&vec!["d"; 100].join("/")).is_err());
    }

    #[test]
    fn unique_path_numbers_collisions() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(unique_path(dir.path(), "a.txt"), dir.path().join("a.txt"));
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        assert_eq!(unique_path(dir.path(), "a.txt"), dir.path().join("a (1).txt"));
        std::fs::write(dir.path().join("a (1).txt"), "").unwrap();
        assert_eq!(unique_path(dir.path(), "a.txt"), dir.path().join("a (2).txt"));
        std::fs::write(dir.path().join("noext"), "").unwrap();
        assert_eq!(unique_path(dir.path(), "noext"), dir.path().join("noext (1)"));
    }
}
