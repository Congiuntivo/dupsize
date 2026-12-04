//! The rules engine: what Deja Dup would exclude from a backup.
//!
//! Mirrors Deja Dup semantics exactly:
//! - user exclude-list entries are literal paths; wildcard entries are dead
//!   (Deja Dup silently ignores them, so we do too, but we report them)
//! - a set of built-in ignores is always applied (some use simple globs)
//! - marker files (.deja-dup-ignore / CACHEDIR.TAG) prune a directory's
//!   contents, like restic's --exclude-if-present

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

pub const MARKERS: [&str; 2] = [".deja-dup-ignore", "CACHEDIR.TAG"];

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Rules {
    /// Walk roots (Deja Dup include-list, default $HOME).
    pub roots: Vec<PathBuf>,
    /// Resolved literal excludes from the user's exclude-list. Honored.
    pub literals: Vec<PathBuf>,
    /// Raw exclude-list entries containing wildcards. Dead: Deja Dup drops
    /// them (missing paths are dropped, existing ones get the `*` escaped).
    pub dead: Vec<String>,
    /// Built-in ignores, `~` already expanded. `*` matches within one path
    /// component.
    pub builtins: Vec<String>,
}

impl Rules {
    /// Read live settings via gsettings. Fails without a session bus (cron);
    /// the snapshot fallback lives in [`Rules::load`].
    pub fn from_gsettings() -> Result<Rules, String> {
        let excludes = get_strv("exclude-list")?;
        let includes = get_strv("include-list")?;

        let mut rules = Rules::default();

        for raw in includes {
            rules.roots.push(resolve_entry(&raw));
        }
        if rules.roots.is_empty() {
            rules.roots.push(home());
        }

        for raw in excludes {
            if is_dead_wildcard(&raw) {
                rules.dead.push(raw);
            } else {
                rules.literals.push(resolve_entry(&raw));
            }
        }

        rules.builtins = builtin_patterns();
        Ok(rules)
    }

    /// Live gsettings when available; else the snapshot (cron has no
    /// session bus). No guessing: a missing snapshot is an error that
    /// says how to fix it.
    pub fn load() -> Result<(Rules, Source), String> {
        match Rules::from_gsettings() {
            Ok(r) => Ok((r, Source::Live)),
            Err(live_err) => {
                let path = snapshot_path()
                    .ok_or_else(|| "could not determine the config directory".to_string())?;
                if !path.is_file() {
                    return Err(format!(
                        "gsettings unavailable ({live_err}) and no rules snapshot at {}; \
                         run 'dupsize rules snapshot'",
                        path.display()
                    ));
                }
                let text = fs::read_to_string(&path)
                    .map_err(|e| format!("could not read {}: {e}", path.display()))?;
                let rules: Rules = serde_json::from_str(&text).map_err(|e| {
                    format!("{} is not a valid rules snapshot: {e}", path.display())
                })?;
                Ok((rules, Source::Snapshot(path)))
            }
        }
    }

    /// Would Deja Dup exclude this path? Literal match or built-in glob.
    /// Only meaningful for children of the walk root: like restic, excludes
    /// never apply to a source passed explicitly on the command line.
    pub fn is_excluded(&self, path: &Path) -> bool {
        if self.literals.iter().any(|l| l == path) {
            return true;
        }
        match path.to_str() {
            Some(s) => self.builtins.iter().any(|p| glob_match(p, s)),
            None => false,
        }
    }
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Where the rules came from: live gsettings or the cron snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Live,
    Snapshot(PathBuf),
}

/// The cron fallback snapshot: $XDG_CONFIG_HOME/dupsize/rules.json.
pub fn snapshot_path() -> Option<PathBuf> {
    dirs::config_dir().map(|c| c.join("dupsize").join("rules.json"))
}

/// Persist the live gsettings rules as the cron fallback. Needs the
/// session bus: run it from a desktop session (`dupsize rules snapshot`,
/// or `dupsize init`, which also writes one).
pub fn write_snapshot() -> Result<PathBuf, String> {
    let rules = Rules::from_gsettings()?;
    let path =
        snapshot_path().ok_or_else(|| "could not determine the config directory".to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(&rules)
        .map_err(|e| format!("could not serialize rules: {e}"))?;
    fs::write(&path, json).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(path)
}

/// `gsettings get org.gnome.DejaDup <key>` as a string list.
fn get_strv(key: &str) -> Result<Vec<String>, String> {
    let out = Command::new("gsettings")
        .args(["get", "org.gnome.DejaDup", key])
        .output()
        .map_err(|e| format!("could not run gsettings: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("gsettings get {key} failed: {stderr}"));
    }
    Ok(parse_gvariant_strv(&String::from_utf8_lossy(&out.stdout)))
}

/// Extract the single-quoted strings from GVariant text like
/// `['$TRASH', '/home/a/.cache']`, honoring `\'` escapes.
pub fn parse_gvariant_strv(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut escaped = false;
    for c in s.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
        } else if in_str && c == '\\' {
            escaped = true;
        } else if c == '\'' {
            if in_str {
                out.push(std::mem::take(&mut cur));
            }
            in_str = !in_str;
        } else if in_str {
            cur.push(c);
        }
    }
    out
}

/// Deja Dup treats exclude-list entries as literal paths; any wildcard makes
/// the entry useless (it is silently dropped or matched literally).
fn is_dead_wildcard(entry: &str) -> bool {
    entry.contains('*') || entry.contains('?')
}

/// Resolve one exclude/include entry: keywords, `~` and relative paths.
/// Mirrors Deja Dup's parse_keywords + resolve_user_dir.
pub fn resolve_entry(raw: &str) -> PathBuf {
    let h = home();
    let mut s = raw.to_string();
    for (kw, val) in keywords() {
        if s.contains(kw.as_str()) {
            s = s.replace(kw.as_str(), &val);
        }
    }
    if s.starts_with('~') {
        s = s.replacen('~', &h.to_string_lossy(), 1);
    }
    if s.starts_with('/') {
        PathBuf::from(s)
    } else {
        h.join(s)
    }
}

/// XDG-ish keywords Deja Dup understands, as (keyword, replacement).
fn keywords() -> Vec<(String, String)> {
    let h = home().to_string_lossy().into_owned();
    let mut kw: Vec<(String, String)> = vec![
        ("$HOME".into(), h.clone()),
        ("$USER".into(), std::env::var("USER").unwrap_or_default()),
        ("$TRASH".into(), format!("{h}/.local/share/Trash")),
    ];
    let xdg = [
        ("$DESKTOP", dirs::desktop_dir()),
        ("$DOCUMENTS", dirs::document_dir()),
        ("$DOWNLOAD", dirs::download_dir()),
        ("$MUSIC", dirs::audio_dir()),
        ("$PICTURES", dirs::picture_dir()),
        ("$PUBLIC_SHARE", dirs::public_dir()),
        ("$TEMPLATES", dirs::template_dir()),
        ("$VIDEOS", dirs::video_dir()),
    ];
    for (name, dir) in xdg {
        if let Some(d) = dir {
            kw.push((name.into(), d.to_string_lossy().into_owned()));
        }
    }
    kw
}

/// Built-in always-ignored locations, from the Deja Dup source and docs.
fn builtin_patterns() -> Vec<String> {
    let h = home().to_string_lossy().into_owned();
    let mut p: Vec<String> = vec![
        format!("{h}/.cache"),
        format!("{h}/.ccache"),
        format!("{h}/.gvfs"),
        format!("{h}/.Private"),
        format!("{h}/.steam/root"),
        format!("{h}/.local/share/Steam"),
        format!("{h}/.var/app/*/cache"),
        format!("{h}/.var/app/*/config/Cache"),
        format!("{h}/.var/app/*/config/Code Cache"),
        format!("{h}/.config/*/Cache"),
        format!("{h}/.config/*/Code Cache"),
        format!("{h}/snap/*/*/.cache"),
        format!("{h}/.xsession-errors"),
        "/dev".into(),
        "/proc".into(),
        "/run".into(),
        "/sys".into(),
        "/tmp".into(),
    ];
    p.sort();
    p
}

/// Shell-style glob where `*` matches any run of characters except `/`.
/// Everything else matches literally (case-sensitive, like restic).
pub fn glob_match(pattern: &str, path: &str) -> bool {
    fn m(p: &[char], s: &[char]) -> bool {
        if p.is_empty() {
            return s.is_empty();
        }
        if p[0] == '*' {
            // '*' swallows at most up to the next '/'.
            for i in 0..=s.len() {
                if i > 0 && s[i - 1] == '/' {
                    break;
                }
                if m(&p[1..], &s[i..]) {
                    return true;
                }
            }
            false
        } else {
            !s.is_empty() && p[0] == s[0] && m(&p[1..], &s[1..])
        }
    }
    m(
        &pattern.chars().collect::<Vec<_>>(),
        &path.chars().collect::<Vec<_>>(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gvariant_strv() {
        assert_eq!(
            parse_gvariant_strv("['$TRASH', '/home/a/.cache']"),
            vec!["$TRASH", "/home/a/.cache"]
        );
        assert_eq!(parse_gvariant_strv("['it\\'s', 'x']"), vec!["it's", "x"]);
        assert_eq!(parse_gvariant_strv("@as []"), Vec::<String>::new());
    }

    #[test]
    fn detects_dead_wildcards() {
        assert!(is_dead_wildcard("/home/a/**/node_modules"));
        assert!(is_dead_wildcard("*.pyc"));
        assert!(!is_dead_wildcard("/home/a/.cache"));
    }

    #[test]
    fn glob_matches_within_one_component() {
        let pat = "/h/.var/app/*/cache";
        assert!(glob_match(pat, "/h/.var/app/org.gnome.Foo/cache"));
        assert!(!glob_match(pat, "/h/.var/app/org.gnome.Foo/config/cache"));
        assert!(!glob_match(pat, "/h/.var/app/a/b/cache"));
        assert!(glob_match(
            "/h/.config/*/Code Cache",
            "/h/.config/Bar/Code Cache"
        ));
        assert!(!glob_match(
            "/h/.config/*/Code Cache",
            "/h/.config/Bar/cache"
        ));
    }

    #[test]
    fn resolves_keywords_and_relative_paths() {
        let trash = resolve_entry("$TRASH");
        assert!(trash.ends_with(".local/share/Trash"));
        assert!(trash.is_absolute());

        let rel = resolve_entry("some/dir");
        assert!(rel.starts_with(dirs::home_dir().unwrap()));
        assert!(rel.ends_with("some/dir"));

        assert_eq!(resolve_entry("/abs/path"), PathBuf::from("/abs/path"));
    }

    #[test]
    fn builtin_list_is_populated() {
        let b = builtin_patterns();
        assert!(b.iter().any(|p| p.ends_with("/.cache")));
        assert!(b.iter().any(|p| p.ends_with("/.var/app/*/cache")));
    }

    #[test]
    fn snapshot_round_trips() {
        let rules = Rules {
            roots: vec![PathBuf::from("/home/a")],
            literals: vec![PathBuf::from("/home/a/.cache")],
            dead: vec!["**".into()],
            builtins: vec!["/home/a/.cache".into()],
        };
        let json = serde_json::to_string(&rules).unwrap();
        let back: Rules = serde_json::from_str(&json).unwrap();
        assert_eq!(back.roots, rules.roots);
        assert_eq!(back.literals, rules.literals);
        assert_eq!(back.dead, rules.dead);
        assert_eq!(back.builtins, rules.builtins);
    }
}
