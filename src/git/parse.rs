//! Pure parsers for the output of the allowlisted Git commands, and remote-URL sanitization.

use serde::Serialize;

/// Files listed per category in a status (counts are always exact).
pub const MAX_LISTED_FILES: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

/// `--attr-source` exists from Git 2.41.0 (§6).
pub const MIN_HARDENED: Version = Version(2, 41, 0);
/// Safe mode for older Git (§6, v0.2.2) needs `git config --show-scope` (Git 2.26.0).
pub const MIN_SAFE_MODE: Version = Version(2, 26, 0);

/// `git version 2.43.0` (also `2.39.3 (Apple Git-145)`, `2.43.0.windows.1`, `2.44.0-rc1`).
pub fn parse_version(out: &str) -> Option<Version> {
    let rest = out.trim().strip_prefix("git version ")?;
    let mut nums = rest
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().ok());
    let major = nums.next()??;
    let minor = nums.next()??;
    let patch = nums.next().flatten().unwrap_or(0);
    Some(Version(major, minor, patch))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Files {
    pub staged: Vec<String>,
    pub modified: Vec<String>,
    pub untracked: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// `None` when detached or unborn without a name.
    pub branch: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub staged: u32,
    pub modified: u32,
    pub untracked: u32,
    pub files: Files,
}

fn push_capped(list: &mut Vec<String>, path: &str) {
    if list.len() < MAX_LISTED_FILES {
        list.push(path.to_string());
    }
}

/// `git status --porcelain=v2 --branch -z`. Returns `None` for output that does not look like it.
pub fn parse_status(raw: &[u8]) -> Option<Status> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut st = Status::default();
    let mut fields = text.split('\0');
    while let Some(rec) = fields.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(h) = rec.strip_prefix("# ") {
            let (key, value) = h.split_once(' ').unwrap_or((h, ""));
            match key {
                "branch.head" if value == "(detached)" => st.detached = true,
                "branch.head" => st.branch = Some(value.to_string()),
                "branch.upstream" => st.upstream = Some(value.to_string()),
                "branch.ab" => {
                    let mut it = value.split(' ');
                    st.ahead = it.next()?.strip_prefix('+')?.parse().ok();
                    st.behind = it.next()?.strip_prefix('-')?.parse().ok();
                }
                _ => {} // branch.oid, stash and future headers
            }
            continue;
        }
        let (kind, rest) = rec.split_at_checked(1)?;
        let rest = rest.strip_prefix(' ')?;
        let (xy, path) = match kind {
            // 1 XY sub mH mI mW hH hI path
            "1" => {
                let p: Vec<&str> = rest.splitn(8, ' ').collect();
                (*p.first()?, *p.get(7)?)
            }
            // 2 XY sub mH mI mW hH hI Xscore path \0 origPath
            "2" => {
                let p: Vec<&str> = rest.splitn(9, ' ').collect();
                fields.next()?; // the original path
                (*p.first()?, *p.get(8)?)
            }
            // u XY sub m1 m2 m3 mW h1 h2 h3 path: unmerged, counted as modified
            "u" => {
                let p: Vec<&str> = rest.splitn(10, ' ').collect();
                st.modified += 1;
                push_capped(&mut st.files.modified, p.get(9)?);
                continue;
            }
            "?" => {
                st.untracked += 1;
                push_capped(&mut st.files.untracked, rest);
                continue;
            }
            "!" => continue,
            _ => return None,
        };
        let mut xy = xy.chars();
        let (x, y) = (xy.next()?, xy.next()?);
        if x != '.' {
            st.staged += 1;
            push_capped(&mut st.files.staged, path);
        }
        if y != '.' {
            st.modified += 1;
            push_capped(&mut st.files.modified, path);
        }
    }
    Some(st)
}

/// `git config -z --get-regexp ^filter\..*\.(clean|smudge|process)$`: each entry is
/// `key\nvalue\0` (or `key\0` without a value). Returns the driver names (deduplicated, in
/// order), or `None` when any entry is not a `filter.<name>.<var>` key whose name
/// `-c filter.<name>.<var>=` carries back **byte for byte** (§6; v0.1.0 review H1). A lossy decode
/// would build the override for another name and leave the real driver active, so the caller
/// then does not run `status`: when a name cannot be represented exactly, refuse; never
/// approximate.
pub fn filter_driver_names(raw: &[u8]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        push_driver(&mut out, entry_key(entry))?;
    }
    Some(out)
}

/// What safe mode learns from `git config -z --show-scope --get-regexp ^filter\.` (§6, v0.2.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedFilters {
    /// A `filter.*` key in a scope other than `global` or `system`: the repository's own
    /// configuration (`local`, `worktree`, a file included from either) or a scope this parser
    /// does not know. Safe mode does not run `status` then.
    pub repository_scoped: bool,
    /// The driver names to neutralize, as [`filter_driver_names`] returns them; `None` when one
    /// cannot be carried back exactly.
    pub drivers: Option<Vec<String>>,
}

/// `git config -z --show-scope --get-regexp ^filter\.`: each entry is `scope\0key\nvalue\0` (or
/// `scope\0key\0` without a value); an included file reports the scope of the file that includes
/// it. Every `filter.*` key counts for the scope; only `filter.<name>.(clean|smudge|process)` keys
/// name drivers (`filter.<name>.required` and keys without a subsection run nothing). `None` for
/// output that is not scope/entry pairs of `filter.*` keys.
pub fn scoped_filter_config(raw: &[u8]) -> Option<ScopedFilters> {
    let mut tokens = raw.split(|b| *b == 0);
    let mut repository_scoped = false;
    let mut drivers = Some(Vec::new());
    while let Some(scope) = tokens.next() {
        if scope.is_empty() {
            // The terminator after the last entry, and nothing else.
            if !tokens.all(<[u8]>::is_empty) {
                return None;
            }
            break;
        }
        let key = entry_key(tokens.next()?);
        if !key.starts_with(b"filter.") {
            return None;
        }
        repository_scoped |= !matches!(scope, b"global" | b"system");
        let rest = &key[b"filter.".len()..];
        let is_driver = rest.contains(&b'.')
            && [&b".clean"[..], b".smudge", b".process"]
                .iter()
                .any(|var| rest.ends_with(var));
        if is_driver {
            drivers = drivers.and_then(|mut d| push_driver(&mut d, key).map(|()| d));
        }
    }
    Some(ScopedFilters {
        repository_scoped,
        drivers,
    })
}

/// The key of a `git config -z` entry (`key\nvalue` or `key`).
fn entry_key(entry: &[u8]) -> &[u8] {
    entry.split(|b| *b == b'\n').next().unwrap_or(entry)
}

/// Add the driver that `key` names to `out` (once), or `None` when `key` is not a
/// `filter.<name>.<var>` key whose name `-c` carries back exactly.
fn push_driver(out: &mut Vec<String>, key: &[u8]) -> Option<()> {
    let name = std::str::from_utf8(key).ok().and_then(driver_name)?;
    if !out.iter().any(|n| n == name) {
        out.push(name.to_string());
    }
    Some(())
}

/// The `<name>` of `filter.<name>.(clean|smudge|process)`, if `-c` cannot misparse it: Git splits
/// `-c` at the first `=` (a name containing `=` would set a different key) and rejects a newline;
/// every control character is refused with it.
fn driver_name(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("filter.")?;
    let name = ["clean", "smudge", "process"]
        .iter()
        .find_map(|var| rest.strip_suffix(var)?.strip_suffix('.'))?;
    (!name.is_empty() && !name.contains('=') && !name.chars().any(char::is_control)).then_some(name)
}

/// `git config -z --get-regexp ^(extensions\.partialclone|remote\..*\.(promisor|partialclonefilter))$`:
/// whether the repository is (or claims to be) a partial clone: `extensions.partialClone =
/// <remote>`, `remote.<name>.promisor` true (a key without a value is true, as in Git), or any
/// `remote.<name>.partialCloneFilter` (v0.2.2; counted whatever its value: erring towards
/// "partial clone" only ever withholds `status` and `log`).
pub fn any_promisor(raw: &[u8]) -> bool {
    raw.split(|b| *b == 0).any(|entry| {
        let text = String::from_utf8_lossy(entry);
        let (key, value) = match text.split_once('\n') {
            Some((k, v)) => (k, Some(v)),
            None => (text.as_ref(), None),
        };
        if key == "extensions.partialclone" {
            return value.is_some_and(|v| !v.is_empty());
        }
        if key.starts_with("remote.") && key.ends_with(".partialclonefilter") {
            return true;
        }
        key.starts_with("remote.")
            && key.ends_with(".promisor")
            && value.is_none_or(|v| {
                ["true", "yes", "on", "1"]
                    .iter()
                    .any(|t| v.eq_ignore_ascii_case(t))
            })
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    pub author: String,
    pub time: i64,
}

/// `git log -1 --format=%H%x00%s%x00%an%x00%at`.
pub fn parse_log(raw: &[u8]) -> Option<Commit> {
    let text = String::from_utf8_lossy(raw);
    let mut it = text.trim_end_matches('\n').split('\0');
    let hash = it.next()?.to_string();
    if hash.len() < 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let subject = it.next()?.to_string();
    let author = it.next()?.to_string();
    let time = it.next()?.trim().parse().ok()?;
    Some(Commit {
        hash,
        subject: clean(&subject, 500),
        author: clean(&author, 200),
        time,
    })
}

/// Drop control characters and cap the length (display safety; never interpreted).
pub fn clean(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

/// Remove credentials from a remote URL before it is stored or shown (§6): userinfo in
/// `scheme://user:pass@host/…` and in scp-like `user[:pass]@host:path`, and any query or
/// fragment of a `scheme://` URL.
///
/// Userinfo normally ends at the last `@` before the first `/`. A password with an unescaped
/// `/` puts that `@` behind the slash: Git would not read a credential there, but a person
/// wrote one, so such an `@` ends the userinfo too when what precedes it can hold a password
/// (a `:` in a `scheme://` URL; another `host:path` after it in the scp-like form). When in
/// doubt the text before the `@` is dropped: a mangled display string is better than a shown
/// secret (v0.1.0 review L1).
pub fn sanitize_remote_url(url: &str) -> String {
    let url = clean(url.trim(), 1024);
    // `[user@]host:path` is scp-like only if no '/' comes before the first ':'.
    let scp_like = |s: &str| s.find(':').is_some_and(|colon| !s[..colon].contains('/'));
    // The later of the two ends (`None` is smaller than any position).
    let userinfo_end = |s: &str, behind_slash: &dyn Fn(usize) -> bool| {
        let slash = s.find('/').unwrap_or(s.len());
        let in_authority = s[..slash].rfind('@');
        in_authority.max(s.rfind('@').filter(|at| behind_slash(*at)))
    };
    if let Some((scheme, rest)) = url.split_once("://") {
        let rest = rest.split(['?', '#']).next().unwrap_or("");
        let end = userinfo_end(rest, &|at| rest[..at].contains(':'));
        return format!("{scheme}://{}", end.map_or(rest, |at| &rest[at + 1..]));
    }
    if scp_like(&url) {
        let end = userinfo_end(&url, &|at| scp_like(&url[at + 1..]));
        return end.map_or(url.as_str(), |at| &url[at + 1..]).to_string();
    }
    url // a local path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(
            parse_version("git version 2.43.0\n"),
            Some(Version(2, 43, 0))
        );
        assert_eq!(
            parse_version("git version 2.39.3 (Apple Git-145)"),
            Some(Version(2, 39, 3))
        );
        assert_eq!(
            parse_version("git version 2.43.0.windows.1"),
            Some(Version(2, 43, 0))
        );
        assert_eq!(parse_version("git version 2.44"), Some(Version(2, 44, 0)));
        assert_eq!(parse_version("hg 1.0"), None);
        assert!(Version(2, 40, 9) < MIN_HARDENED && Version(2, 41, 0) >= MIN_HARDENED);
    }

    #[test]
    fn status_counts_lists_and_branch_headers() {
        let raw = b"# branch.oid 1234567890123456789012345678901234567890\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -3\0\
1 M. N... 100644 100644 100644 aaaa bbbb staged.txt\0\
1 .M N... 100644 100644 100644 aaaa bbbb dir/with space.txt\0\
1 MM N... 100644 100644 100644 aaaa bbbb both.txt\0\
2 R. N... 100644 100644 100644 aaaa bbbb R100 new name.txt\0old name.txt\0\
u UU N... 100644 100644 100644 100644 a b c conflict.txt\0\
? untracked dir/\0! ignored.log\0";
        let st = parse_status(raw).unwrap();
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!(st.upstream.as_deref(), Some("origin/main"));
        assert_eq!((st.ahead, st.behind), (Some(2), Some(3)));
        assert_eq!((st.staged, st.modified, st.untracked), (3, 3, 1));
        assert_eq!(st.files.staged, ["staged.txt", "both.txt", "new name.txt"]);
        assert_eq!(
            st.files.modified,
            ["dir/with space.txt", "both.txt", "conflict.txt"]
        );
        assert_eq!(st.files.untracked, ["untracked dir/"]);
        assert!(!st.detached);
    }

    #[test]
    fn detached_unborn_and_clean_states() {
        let st = parse_status(b"# branch.oid abc\0# branch.head (detached)\0").unwrap();
        assert!(st.detached && st.branch.is_none());
        let st = parse_status(b"# branch.oid (initial)\0# branch.head main\0").unwrap();
        assert_eq!(st.branch.as_deref(), Some("main"));
        assert_eq!((st.ahead, st.upstream), (None, None));
        assert_eq!(parse_status(b"").unwrap(), Status::default());
        assert!(parse_status(b"garbage").is_none());
        assert!(parse_status(b"\xff\xfe").is_none());
        assert!(parse_status(b"# branch.ab 2 3\0").is_none());
    }

    #[test]
    fn file_lists_are_capped_but_counts_are_exact() {
        let mut raw = Vec::new();
        for i in 0..250 {
            raw.extend_from_slice(format!("? f{i}\0").as_bytes());
        }
        let st = parse_status(&raw).unwrap();
        assert_eq!(st.untracked, 250);
        assert_eq!(st.files.untracked.len(), MAX_LISTED_FILES);
    }

    #[test]
    fn filter_driver_names_from_config_output() {
        let raw = b"filter.lfs.clean\ngit-lfs clean -- %f\0filter.lfs.smudge\ngit-lfs smudge\0filter.a.b.process\nx\0filter.novalue.clean\0filter.x.clean.smudge\nz\0";
        let names = filter_driver_names(raw).unwrap();
        assert_eq!(names, ["lfs", "a.b", "novalue", "x.clean"]);
        assert_eq!(filter_driver_names(b""), Some(Vec::new()));
        // Valid UTF-8 is carried exactly, U+FFFD included (it is a character like any other).
        let raw = "filter.caf\u{e9} \u{fffd}\"'.smudge\nx\0".as_bytes();
        let names = filter_driver_names(raw).unwrap();
        assert_eq!(names, ["caf\u{e9} \u{fffd}\"'"]);
    }

    /// v0.1.0 review H1: one name that `-c` cannot carry exactly refuses the whole list, however
    /// many good names surround it.
    #[test]
    fn a_filter_driver_name_that_cannot_be_passed_back_exactly_refuses_the_list() {
        let cases: [(&str, &[u8]); 10] = [
            ("invalid UTF-8", b"filter.ev\xffil.clean\nx\0"),
            ("Latin-1", b"filter.caf\xe9.clean\nx\0"),
            ("truncated UTF-8 sequence", b"filter.a\xc3.process\nx\0"),
            ("'=' in the name", b"filter.x=y.clean\nz\0"),
            ("empty name", b"filter..clean\nz\0"),
            ("control character", b"filter.a\x1bb.smudge\nz\0"),
            (
                "C1 control character",
                "filter.a\u{85}b.clean\nz\0".as_bytes(),
            ),
            ("DEL", b"filter.a\x7fb.clean\nz\0"),
            ("another key", b"other.key\nv\0"),
            ("no variable", b"filter.name\nv\0"),
        ];
        for (what, bad) in cases {
            assert_eq!(filter_driver_names(bad), None, "{what}");
            let mut raw = b"filter.lfs.clean\nok\0".to_vec();
            raw.extend_from_slice(bad);
            raw.extend_from_slice(b"filter.other.smudge\nok\0");
            assert_eq!(filter_driver_names(&raw), None, "{what}, among good names");
        }
    }

    /// Safe mode (v0.2.2): any `filter.*` key outside the user's own scopes marks the repository;
    /// drivers of every scope are collected with the same exact-or-refuse rule.
    #[test]
    fn scoped_filter_config_finds_repository_keys_and_every_driver() {
        let parsed = |raw: &[u8]| scoped_filter_config(raw).unwrap();
        assert_eq!(
            parsed(b""),
            ScopedFilters {
                repository_scoped: false,
                drivers: Some(vec![])
            }
        );
        let global = b"global\0filter.lfs.clean\ngit-lfs clean -- %f\0global\0filter.lfs.required\ntrue\0system\0filter.sys.process\nx\0";
        assert_eq!(
            parsed(global),
            ScopedFilters {
                repository_scoped: false,
                drivers: Some(vec!["lfs".into(), "sys".into()])
            }
        );
        // Any filter key in any other scope, a driver or not, with or without a value.
        for scope in [
            "local", "worktree", "command", "unknown", "Global", "future",
        ] {
            for key in [
                "filter.x.clean\ny",
                "filter.x.required\ntrue",
                "filter.x.smudge",
            ] {
                let mut raw = global.to_vec();
                raw.extend_from_slice(format!("{scope}\0{key}\0").as_bytes());
                assert!(parsed(&raw).repository_scoped, "{scope} {key}");
            }
        }
        // Keys that name no driver are skipped, not refused; a driver name that `-c` cannot carry
        // exactly refuses the driver list (whatever its scope).
        assert_eq!(
            parsed(b"global\0filter.clean\nx\0global\0filter.a=b.required\nx\0").drivers,
            Some(vec![])
        );
        for bad in [
            &b"global\0filter.ev\xffil.clean\nx\0"[..],
            b"global\0filter.x=y.smudge\nx\0",
            b"global\0filter..process\nx\0",
        ] {
            let p = parsed(bad);
            assert_eq!(p.drivers, None, "{bad:?}");
            assert!(!p.repository_scoped);
        }
        let mut raw = b"local\0filter.ev\xffil.clean\nx\0".to_vec();
        raw.extend_from_slice(b"global\0filter.lfs.clean\nx\0");
        assert!(parsed(&raw).repository_scoped && parsed(&raw).drivers.is_none());
        // Output that is not scope/entry pairs of filter keys.
        for bad in [
            &b"global\0"[..],
            b"global\0core.fsmonitor\nx\0",
            b"global\0filter.a.clean\nx\0\0local\0filter.b.clean\0",
            b"filter.a.clean\nx\0",
        ] {
            assert_eq!(scoped_filter_config(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn log_line() {
        let h = "a".repeat(40);
        let raw = format!("{h}\x00Fix \u{1b}[31mthe bug\x00Ada\x001700000000\n");
        let c = parse_log(raw.as_bytes()).unwrap();
        assert_eq!(c.hash, h);
        assert_eq!(
            c.subject, "Fix [31mthe bug",
            "control characters are dropped"
        );
        assert_eq!((c.author.as_str(), c.time), ("Ada", 1_700_000_000));
        assert!(parse_log(b"").is_none());
        assert!(parse_log(b"nothex\x00s\x00a\x001\n").is_none());
    }

    #[test]
    fn remote_urls_lose_credentials() {
        let cases = [
            (
                "https://user:pa55@github.com/o/r.git",
                "https://github.com/o/r.git",
            ),
            ("https://ghp_TOKEN@github.com/o/r", "https://github.com/o/r"),
            ("https://a@b@host/x", "https://host/x"),
            ("https://host/r.git?token=abc#frag", "https://host/r.git"),
            ("ssh://git@host:22/r.git", "ssh://host:22/r.git"),
            ("git@github.com:o/r.git", "github.com:o/r.git"),
            ("host:o/r.git", "host:o/r.git"),
            ("/srv/git/r.git", "/srv/git/r.git"),
            ("./rel/path:with-colon", "./rel/path:with-colon"),
            ("https://host", "https://host"),
            ("  https://u:p@h/x\n", "https://h/x"),
            ("ssh://git@[::1]:22/r.git", "ssh://[::1]:22/r.git"),
            // v0.1.0 review L1: a password in the scp-like form, and a '/' in a password.
            (
                "user:s3cr3tpw@host.example:team/repo.git",
                "host.example:team/repo.git",
            ),
            ("https://user:pa/ss@host/x", "https://host/x"),
            ("https://user/name:pw@host/x", "https://host/x"),
            (
                "user:pa/ss@host.example:team/repo.git",
                "host.example:team/repo.git",
            ),
            ("https://user:p@ss/w@rd@host/x?t=1", "https://host/x"),
            ("user:p@ss/w@rd@host:team/r.git", "host:team/r.git"),
            // An '@' in a path, with nothing before it that could be a password, stays.
            ("https://host/@scope/pkg.git", "https://host/@scope/pkg.git"),
            ("https://git@host/o/r@v2", "https://host/o/r@v2"),
            ("host:o/r@v2.git", "host:o/r@v2.git"),
            ("git@host:o/r@v2.git", "host:o/r@v2.git"),
            // In doubt (a ':' before an '@' in the path), the text before the '@' goes.
            ("https://host:8443/@scope/pkg", "https://scope/pkg"),
            // The forms GitHub and GitLab hand out (the sanitizer goes by shape, not by host).
            ("https://github.com/o/r.git", "https://github.com/o/r.git"),
            (
                "https://x-access-token:ghs_SYNTHETIC@github.com/o/r.git",
                "https://github.com/o/r.git",
            ),
            (
                "https://user:ghp_SYNTHETIC@github.com/o/r",
                "https://github.com/o/r",
            ),
            ("git@github.com:o/r.git", "github.com:o/r.git"),
            ("ssh://git@github.com/o/r.git", "ssh://github.com/o/r.git"),
            (
                "ssh://git@ssh.github.com:443/o/r.git",
                "ssh://ssh.github.com:443/o/r.git",
            ),
            (
                "https://gitlab.com/group/sub/r.git",
                "https://gitlab.com/group/sub/r.git",
            ),
            (
                "https://oauth2:glpat-SYNTHETIC@gitlab.com/group/sub/r.git",
                "https://gitlab.com/group/sub/r.git",
            ),
            (
                "https://gitlab-ci-token:SYNTHETIC@gitlab.example.com/g/r.git",
                "https://gitlab.example.com/g/r.git",
            ),
            (
                "git@gitlab.com:group/sub/r.git",
                "gitlab.com:group/sub/r.git",
            ),
            (
                "ssh://git@gitlab.example.com:2222/group/r.git",
                "ssh://gitlab.example.com:2222/group/r.git",
            ),
        ];
        for (raw, want) in cases {
            assert_eq!(sanitize_remote_url(raw), want, "{raw}");
        }
        // Whatever the shape, a password before an '@' never survives.
        for raw in [
            "https://u:SECRETpw@h/x",
            "u:SECRETpw@h:x/y",
            "https://u:SECRET/pw@h/x",
            "u:SECRET/pw@h:x/y",
            "ssh://u:SECRETpw@h:22/x#SECRETpw",
        ] {
            assert!(!sanitize_remote_url(raw).contains("SECRET"), "{raw}");
        }
    }

    #[test]
    fn promisor_remotes_are_recognized_from_config_output() {
        assert!(any_promisor(b"extensions.partialclone\norigin\0"));
        assert!(any_promisor(b"remote.origin.promisor\ntrue\0"));
        assert!(
            any_promisor(b"remote.a.b.promisor\0"),
            "no value means true"
        );
        assert!(any_promisor(
            b"remote.x.promisor\nfalse\0remote.y.promisor\nYes\0"
        ));
        assert!(!any_promisor(b"remote.origin.promisor\nfalse\0"));
        assert!(!any_promisor(b"extensions.partialclone\n\0"));
        assert!(!any_promisor(b""));
        assert!(!any_promisor(b"remote.origin.url\nx\0"));
        // v0.2.2: a partial clone filter alone counts, whatever its value.
        assert!(any_promisor(
            b"remote.origin.partialclonefilter\nblob:none\0"
        ));
        assert!(any_promisor(b"remote.origin.partialclonefilter\0"));
        assert!(any_promisor(
            b"remote.origin.url\nx\0remote.up.partialclonefilter\n\0"
        ));
    }
}
