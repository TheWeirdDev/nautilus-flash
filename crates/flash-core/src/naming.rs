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

/// Byte length of the UTF-8 sequence a lead byte starts (0 if not a lead).
const fn utf8_width(lead: u8) -> usize {
    match lead {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 0,
    }
}

/// Cuts `stem` to at most `budget` bytes. A valid multi-byte UTF-8
/// character split by the cut is dropped whole; other bytes (non-UTF-8
/// names are legal on Linux) are kept raw and never re-encoded.
fn truncate_stem(stem: &[u8], budget: usize) -> &[u8] {
    if stem.len() <= budget {
        return stem;
    }
    let cut = (budget.saturating_sub(3)..budget)
        .find(|&i| {
            let w = utf8_width(stem[i]);
            i + w > budget
                && stem
                    .get(i..i + w)
                    .is_some_and(|c| std::str::from_utf8(c).is_ok())
        })
        .unwrap_or(budget);
    &stem[..cut]
}

/// The `n`-th candidate name (n >= 1). Truncates the stem on a char boundary
/// so the result never exceeds `NAME_MAX` bytes. An extension too long to
/// leave room for the suffix is treated as part of the stem.
#[must_use]
pub fn copy_name(name: &OsStr, n: u32, is_dir: bool) -> OsString {
    let suffix = if n <= 1 {
        " (copy)".to_owned()
    } else {
        format!(" (copy {n})")
    };
    let (stem, ext) = match split_ext(name.as_bytes(), is_dir) {
        (_, ext) if suffix.len() + ext.len() >= NAME_MAX => (name.as_bytes(), &b""[..]),
        split => split,
    };
    let budget = NAME_MAX - (suffix.len() + ext.len());
    let mut out = truncate_stem(stem, budget).to_vec();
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
    free_copy_path_checked(dir, name, is_dir, |p| Ok(is_free(p)))
}

/// Like [`free_copy_path`], but `probe` may fail (e.g. `EACCES` on `lstat`);
/// the first failure stops the search and is returned as-is instead of
/// being mistaken for an occupied name.
pub fn free_copy_path_checked(
    dir: &Path,
    name: &OsStr,
    is_dir: bool,
    probe: impl Fn(&Path) -> Result<bool, CopyError>,
) -> Result<PathBuf, CopyError> {
    for n in 1..=MAX_ATTEMPTS {
        let candidate = dir.join(copy_name(name, n, is_dir));
        if probe(&candidate)? {
            return Ok(candidate);
        }
    }
    tracing::warn!(dir = %dir.display(), attempts = MAX_ATTEMPTS, "no free copy name");
    Err(CopyError::NoFreeName {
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
    fn non_utf8_long_names_are_cut_as_raw_bytes() {
        // 250 Latin-1 bytes: invalid UTF-8 throughout.
        let mut raw = vec![0xE9u8; 246];
        raw.extend_from_slice(b".txt");
        let out = copy_name(OsStr::from_bytes(&raw), 1, false);
        assert!(out.len() <= NAME_MAX, "len {}", out.len());
        let bytes = out.as_bytes();
        assert!(bytes.ends_with(b" (copy).txt"));
        let stem = &bytes[..bytes.len() - b" (copy).txt".len()];
        assert!(stem.iter().all(|&b| b == 0xE9), "stem was re-encoded");
        assert_eq!(stem.len(), NAME_MAX - b" (copy).txt".len());
    }

    #[test]
    fn non_utf8_name_never_ends_inside_a_utf8_char() {
        // One invalid byte up front, then 3-byte chars cut mid-sequence.
        let mut raw = vec![0xFFu8];
        raw.extend_from_slice("€".repeat(90).as_bytes()); // 270 bytes
        let out = copy_name(OsStr::from_bytes(&raw), 1, true);
        assert!(out.len() <= NAME_MAX);
        let stem = &out.as_bytes()[..out.len() - b" (copy)".len()];
        assert!(std::str::from_utf8(&stem[1..]).is_ok(), "cut inside a char");
    }

    #[test]
    fn huge_extension_is_folded_into_the_stem() {
        let long = format!("a.{}", "x".repeat(250));
        let out = copy_name(OsStr::new(&long), 1, false);
        assert_eq!(out.len(), NAME_MAX);
        let s = out.into_string().unwrap();
        assert!(s.ends_with(" (copy)"), "{s}");
        assert!(s.starts_with("a.xxx"));
    }

    #[test]
    fn exact_fit_is_untouched() {
        let stem = "s".repeat(NAME_MAX - " (copy).txt".len());
        let out = copy_name(OsStr::new(&format!("{stem}.txt")), 1, false);
        assert_eq!(out.len(), NAME_MAX);
        assert_eq!(out.into_string().unwrap(), format!("{stem} (copy).txt"));
    }

    #[test]
    fn checked_probe_error_stops_the_search() {
        let calls = std::cell::Cell::new(0);
        let err = free_copy_path_checked(Path::new("/d"), OsStr::new("a"), false, |p| {
            calls.set(calls.get() + 1);
            Err(CopyError::io(
                "stat",
                p,
                std::io::ErrorKind::PermissionDenied,
            ))
        })
        .unwrap_err();
        assert_eq!(calls.get(), 1);
        assert!(matches!(err, CopyError::Io { op: "stat", .. }), "{err}");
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
