//! "Keep both" names, matching Nautilus: `a.txt` -> `a (copy).txt` -> `a (copy 2).txt`.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::error::CopyError;

/// Compound extensions kept intact (`x.tar.gz` -> `x (copy).tar.gz`).
const COMPOUND_EXTS: &[&[u8]] = &[
    b".tar.gz",
    b".tar.bz2",
    b".tar.xz",
    b".tar.zst",
    b".tar.lz",
    b".tar.lzma",
    b".tar.Z",
];

/// Linux `NAME_MAX`.
const NAME_MAX: usize = 255;
const MAX_ATTEMPTS: u32 = 10_000;

fn split_ext(name: &[u8], is_dir: bool) -> (&[u8], &[u8]) {
    if is_dir {
        return (name, b"");
    }
    if let Some(ext) = COMPOUND_EXTS
        .iter()
        .find(|ext| name.len() > ext.len() && name.ends_with(ext))
    {
        return name.split_at(name.len() - ext.len());
    }
    // A leading dot is a hidden-file marker, not an extension.
    match name.iter().rposition(|&b| b == b'.') {
        Some(0) | None => (name, b""),
        Some(i) => name.split_at(i),
    }
}

/// The `n`-th candidate name (n >= 1). Truncates the stem on a char boundary
/// so the result never exceeds `NAME_MAX` bytes.
#[must_use]
pub fn copy_name(name: &OsStr, n: u32, is_dir: bool) -> OsString {
    let (stem, ext) = split_ext(name.as_bytes(), is_dir);
    let suffix = if n <= 1 {
        " (copy)".to_owned()
    } else {
        format!(" (copy {n})")
    };
    let budget = NAME_MAX.saturating_sub(suffix.len() + ext.len());
    let stem = if stem.len() > budget {
        let s = String::from_utf8_lossy(&stem[..budget]);
        // Lossy decoding of a cut multi-byte char yields U+FFFD; drop it.
        let trimmed = s.trim_end_matches('\u{FFFD}');
        trimmed.as_bytes().to_vec()
    } else {
        stem.to_vec()
    };
    let mut out = stem;
    out.extend_from_slice(suffix.as_bytes());
    out.extend_from_slice(ext);
    OsString::from_vec(out)
}

/// First candidate in `dir` for which `is_free` returns true.
pub fn free_copy_path(
    dir: &Path,
    name: &OsStr,
    is_dir: bool,
    is_free: impl Fn(&Path) -> bool,
) -> Result<PathBuf, CopyError> {
    (1..=MAX_ATTEMPTS)
        .map(|n| dir.join(copy_name(name, n, is_dir)))
        .find(|candidate| is_free(candidate))
        .ok_or_else(|| CopyError::NoFreeName {
            path: dir.join(name),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str, n: u32, dir: bool) -> String {
        copy_name(OsStr::new(s), n, dir).into_string().unwrap()
    }

    #[test]
    fn simple_extension() {
        assert_eq!(name("a.txt", 1, false), "a (copy).txt");
        assert_eq!(name("a.txt", 2, false), "a (copy 2).txt");
    }

    #[test]
    fn compound_extension() {
        assert_eq!(name("src.tar.gz", 1, false), "src (copy).tar.gz");
        assert_eq!(name("x.tar.zst", 3, false), "x (copy 3).tar.zst");
    }

    #[test]
    fn hidden_and_extensionless() {
        assert_eq!(name(".bashrc", 1, false), ".bashrc (copy)");
        assert_eq!(name("Makefile", 1, false), "Makefile (copy)");
        assert_eq!(name(".config.json", 1, false), ".config (copy).json");
    }

    #[test]
    fn directories_never_split() {
        assert_eq!(name("v1.2", 1, true), "v1.2 (copy)");
    }

    #[test]
    fn bare_compound_ext_is_not_split() {
        assert_eq!(name(".tar.gz", 1, false), ".tar (copy).gz");
    }

    #[test]
    fn long_names_fit_name_max_on_char_boundary() {
        let long = format!("{}.txt", "é".repeat(200)); // 400 bytes of stem
        let out = copy_name(OsStr::new(&long), 12, false);
        assert!(out.len() <= NAME_MAX, "len {}", out.len());
        let s = out.into_string().expect("valid utf-8 after truncation");
        assert!(s.ends_with(" (copy 12).txt"));
    }

    #[test]
    fn free_path_skips_taken() {
        let dir = Path::new("/d");
        let taken = [dir.join("a (copy).txt"), dir.join("a (copy 2).txt")];
        let p = free_copy_path(dir, OsStr::new("a.txt"), false, |p| {
            !taken.contains(&p.to_path_buf())
        })
        .unwrap();
        assert_eq!(p, dir.join("a (copy 3).txt"));
    }

    #[test]
    fn free_path_exhaustion_is_an_error() {
        let err = free_copy_path(Path::new("/d"), OsStr::new("a"), false, |_| false).unwrap_err();
        assert!(matches!(err, CopyError::NoFreeName { .. }));
    }
}
