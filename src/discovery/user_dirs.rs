//! The XDG user directories (REQUIREMENTS.md §4.2, v0.2.2): `~/Desktop`, `~/Downloads` and the
//! others are never a project root themselves — a `CLAUDE.md` saved into `~/Downloads` is almost
//! always a download, not a project — while the folders and repositories inside them are
//! discovered as anywhere else. Their names come from `$XDG_CONFIG_HOME/user-dirs.dirs` (localized
//! or renamed folders), read once at startup; a key that is absent or cannot be read falls back to
//! the English default.

use std::path::{Path, PathBuf};

/// The `user-dirs.dirs` keys (`XDG_<KEY>_DIR`) and their English defaults below home.
pub const KEYS: [(&str, &str); 8] = [
    ("DESKTOP", "Desktop"),
    ("DOCUMENTS", "Documents"),
    ("DOWNLOAD", "Downloads"),
    ("MUSIC", "Music"),
    ("PICTURES", "Pictures"),
    ("PUBLICSHARE", "Public"),
    ("TEMPLATES", "Templates"),
    ("VIDEOS", "Videos"),
];

/// The file's name in `$XDG_CONFIG_HOME`.
pub const FILE_NAME: &str = "user-dirs.dirs";
/// A larger file is not read (the English defaults apply): the real one is a few hundred bytes.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;

/// The user directories for `home` from the content of `user-dirs.dirs` (`None`: absent or
/// unreadable). Each key takes the value of its last valid line (`XDG_<KEY>_DIR="$HOME/…"` or
/// `"/…"`, as xdg-user-dirs writes it); otherwise its English default. A key set to the home
/// directory itself is disabled (xdg-user-dirs' convention) and adds nothing: home is never a
/// project root anyway. Deduplicated, in key order.
pub fn parse(content: Option<&[u8]>, home: &Path) -> Vec<PathBuf> {
    let mut chosen: [Option<PathBuf>; KEYS.len()] = Default::default();
    for line in content.unwrap_or_default().split(|b| *b == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            continue; // not UTF-8: as if the line were absent
        };
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let Some(i) = KEYS.iter().position(|(k, _)| {
            key.strip_prefix("XDG_")
                .and_then(|r| r.strip_suffix("_DIR"))
                == Some(*k)
        }) else {
            continue;
        };
        if let Some(path) = value_path(value, home) {
            chosen[i] = Some(path);
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for (i, (_, default)) in KEYS.iter().enumerate() {
        let path = chosen[i].take().unwrap_or_else(|| home.join(default));
        if path != home && !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// A `user-dirs.dirs` value: `"$HOME"`, `"$HOME/<path>"` or `"/<path>"` in double quotes, with
/// backslash escapes. Anything else is `None` (the key keeps its default).
fn value_path(value: &str, home: &Path) -> Option<PathBuf> {
    let inner = value.trim().strip_prefix('"')?.strip_suffix('"')?;
    let (base, rest) = match inner.strip_prefix("$HOME") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => (home.to_path_buf(), rest),
        Some(_) => return None, // `$HOMEX`: another variable
        None if inner.starts_with('/') => (PathBuf::from("/"), inner),
        None => return None, // relative, or another variable
    };
    let mut unescaped = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => unescaped.push(chars.next()?),
            '"' | '$' | '`' => return None, // unescaped: not a value xdg-user-dirs writes
            c => unescaped.push(c),
        }
    }
    let rel = unescaped.trim_start_matches('/');
    if Path::new(rel)
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None; // `..` would name somewhere else
    }
    Some(if rel.is_empty() { base } else { base.join(rel) })
}

/// Read `user-dirs.dirs` from `config_home` (bounded) and return the user directories for `home`,
/// each in its literal and, when the folder exists, its canonical spelling (the walks compare
/// canonical paths). Read at startup, before the sandbox: the file may lie outside the roots.
pub fn load(config_home: &Path, home: &Path) -> Vec<PathBuf> {
    use std::io::Read;
    let file = config_home.join(FILE_NAME);
    let content = std::fs::File::open(&file).ok().and_then(|f| {
        let regular = f.metadata().is_ok_and(|m| m.is_file());
        let mut buf = Vec::new();
        let read = f.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf).ok();
        (regular && read.is_some() && buf.len() as u64 <= MAX_FILE_BYTES).then_some(buf)
    });
    let mut out = Vec::new();
    for dir in parse(content.as_deref(), home) {
        if let Ok(canonical) = std::fs::canonicalize(&dir) {
            if canonical != home && !out.contains(&canonical) {
                out.push(canonical);
            }
        }
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/home/u";

    fn names(dirs: &[PathBuf]) -> Vec<String> {
        dirs.iter().map(|d| d.display().to_string()).collect()
    }

    fn defaults() -> Vec<String> {
        KEYS.iter().map(|(_, d)| format!("{HOME}/{d}")).collect()
    }

    #[test]
    fn without_a_file_the_english_defaults_apply() {
        assert_eq!(names(&parse(None, Path::new(HOME))), defaults());
        assert_eq!(names(&parse(Some(b""), Path::new(HOME))), defaults());
        assert_eq!(
            names(&parse(Some(b"\xff\xfe garbage\n=\n"), Path::new(HOME))),
            defaults()
        );
    }

    /// What xdg-user-dirs-update writes on a German desktop, with one folder renamed by hand and
    /// one disabled (set to home).
    #[test]
    fn renamed_localized_absolute_and_disabled_folders_are_honoured() {
        let file = br#"# This file is written by xdg-user-dirs-update
# If you want to change or add directories, just edit the line you're
# interested in. All local changes will be retained on the next run.
XDG_DESKTOP_DIR="$HOME/Schreibtisch"
XDG_DOWNLOAD_DIR="$HOME/Downloads"
XDG_TEMPLATES_DIR="$HOME/Vorlagen"
XDG_PUBLICSHARE_DIR="$HOME/"
XDG_DOCUMENTS_DIR="$HOME/Dokumente"
XDG_MUSIC_DIR="/srv/media/Musik"
XDG_PICTURES_DIR="$HOME/Bilder mit \"Zitat\""
XDG_VIDEOS_DIR="$HOME"
"#;
        assert_eq!(
            names(&parse(Some(file), Path::new(HOME))),
            [
                "/home/u/Schreibtisch",
                "/home/u/Dokumente",
                "/home/u/Downloads",
                "/srv/media/Musik",
                "/home/u/Bilder mit \"Zitat\"",
                "/home/u/Vorlagen",
            ]
        );
    }

    /// A line that is not a value xdg-user-dirs writes leaves its key at the English default; the
    /// last valid line of a key wins.
    #[test]
    fn unparseable_values_keep_the_default_and_the_last_valid_line_wins() {
        let file = br#"XDG_DOWNLOAD_DIR=$HOME/Unquoted
XDG_DESKTOP_DIR="relative/Desk"
XDG_DOCUMENTS_DIR="$HOMEDIR/Docs"
XDG_MUSIC_DIR="$XDG_DATA_HOME/music"
XDG_PICTURES_DIR="$HOME/../other/Pics"
XDG_VIDEOS_DIR="$HOME/a"b"
XDG_TEMPLATES_DIR="$HOME/First"
XDG_TEMPLATES_DIR="$HOME/Second"
XDG_TEMPLATES_DIR="nope"
XDG_UNKNOWN_DIR="$HOME/Elsewhere"
"#;
        let got = names(&parse(Some(file), Path::new(HOME)));
        let mut want = defaults();
        want[6] = "/home/u/Second".into();
        assert_eq!(got, want);
    }

    #[test]
    fn load_reads_the_file_from_the_config_home_with_canonical_spellings() {
        let t = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(t.path()).unwrap();
        let config = home.join(".config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir(home.join("real-downloads")).unwrap();
        std::os::unix::fs::symlink("real-downloads", home.join("Dl")).unwrap();
        std::fs::write(
            config.join(FILE_NAME),
            "XDG_DOWNLOAD_DIR=\"$HOME/Dl\"\nXDG_DESKTOP_DIR=\"$HOME\"\n",
        )
        .unwrap();
        let dirs = load(&config, &home);
        assert!(dirs.contains(&home.join("Dl")), "{dirs:?}");
        assert!(dirs.contains(&home.join("real-downloads")), "{dirs:?}");
        assert!(!dirs.contains(&home.join("Desktop")), "disabled: {dirs:?}");
        assert!(!dirs.contains(&home), "{dirs:?}");
        assert!(dirs.contains(&home.join("Videos")), "default: {dirs:?}");
        // Too large: the defaults.
        std::fs::write(
            config.join(FILE_NAME),
            vec![b'#'; MAX_FILE_BYTES as usize + 1],
        )
        .unwrap();
        assert!(load(&config, &home).contains(&home.join("Downloads")));
        // Absent: the defaults.
        assert!(load(&home.join("nowhere"), &home).contains(&home.join("Desktop")));
    }
}
