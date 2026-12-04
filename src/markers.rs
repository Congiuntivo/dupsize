//! The ignore planner: find junk directories by name and mark them so the
//! backup skips their contents.
//!
//! Safety rules, by design:
//! - `plan()` only computes; `apply()` is the only thing that writes
//! - idempotent: directories that already hold a marker are skipped and
//!   never descended into (cargo's own target/CACHEDIR.TAG is left alone)
//! - the walk root is never marked
//! - directories excluded by Deja Dup rules are never marked: their
//!   contents do not reach the backup anyway
//! - gitignore-aware marking is opt-in via the patterns file, and then
//!   only for directories git ignores completely and that actually hold
//!   data (gitignored can still be precious: .env, the only copy of a
//!   dataset)

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::rules::{glob_match, Rules, MARKERS};
use crate::walker::{self, WalkOptions};

/// Canonical 43-byte header from the cache directory tagging spec
/// (https://bford.info/cachedir/spec.html). Tools are told to verify it
/// before honoring a tag, so we write the real thing.
pub const CACHEDIR_SIGNATURE: &str = "Signature: 8a477f597d28d172789f06886806bc55";

/// The default patterns file, written by `dupsize init`.
pub const DEFAULT_PATTERNS: &str = "\
# dupsize ignore patterns: one directory-name glob per line.
# A matching directory gets a .deja-dup-ignore marker, so Deja Dup (and
# any restic backup) skips its contents.
# Append '-> CACHEDIR.TAG' to tag a directory as a regenerable cache
# instead; every spec-honoring tool prunes those.
# Blank lines and lines starting with '#' are ignored.

node_modules
venv
.venv
__pycache__
target
build
out
dist
.gradle
.tox
.mypy_cache
# Exact names only: a greedy '*cache*' would also match real source
# directories that happen to be named like caches (e.g. 'dk/cachet').
cache -> CACHEDIR.TAG
.cache -> CACHEDIR.TAG
Cache -> CACHEDIR.TAG

# Gitignore-aware marking: also mark directories that git itself fully
# ignores. Nested .gitignore files, negations and .git/info/exclude are
# all honored, via the same engine ripgrep uses. Only directories git
# ignores completely are candidates, and only if they hold at least
# gitignore-min of backup-visible data, so small ignored things like
# .env stay backed up. Uncomment to enable:
# gitignore = on
# gitignore-min = 100M
";

/// One line of the patterns file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    /// Glob matched against directory names (rules-engine syntax).
    pub glob: String,
    /// Write a spec-valid CACHEDIR.TAG instead of .deja-dup-ignore.
    pub tag_cache: bool,
}

/// The parsed patterns file: name globs plus opt-in settings.
#[derive(Debug, Clone)]
pub struct PatternFile {
    pub patterns: Vec<Pattern>,
    /// Gitignore-aware marking: also mark directories git fully ignores.
    /// Off by default, like the file itself it is opt-in consent.
    pub gitignore: bool,
    /// A gitignored directory only becomes a candidate when it holds at
    /// least this much backup-visible data.
    pub gitignore_min: u64,
}

/// Default size floor for gitignore-aware marking: 100 MiB.
pub const DEFAULT_GITIGNORE_MIN: u64 = 100 * 1024 * 1024;

pub fn parse_file(text: &str) -> Result<PatternFile, String> {
    let mut file = PatternFile {
        patterns: Vec::new(),
        gitignore: false,
        gitignore_min: DEFAULT_GITIGNORE_MIN,
    };
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Lines with '=' are settings. A glob containing '=' would be a
        // very odd directory name, and a typoed setting deserves an
        // error rather than a silent bogus pattern.
        if let Some((key, val)) = line.split_once('=') {
            match key.trim() {
                "gitignore" => {
                    file.gitignore = parse_on_off(val.trim())
                        .map_err(|e| format!("line {}: gitignore {e}", i + 1))?;
                }
                "gitignore-min" => {
                    file.gitignore_min = parse_size(val.trim())
                        .map_err(|e| format!("line {}: gitignore-min {e}", i + 1))?;
                }
                other => {
                    return Err(format!("line {}: unknown setting '{other}'", i + 1));
                }
            }
            continue;
        }
        let (glob, tag_cache) = match line.split_once("->") {
            Some((g, m)) => {
                let m = m.trim();
                if m != "CACHEDIR.TAG" {
                    return Err(format!(
                        "line {}: unknown marker '{m}', expected CACHEDIR.TAG",
                        i + 1
                    ));
                }
                (g.trim(), true)
            }
            None => (line, false),
        };
        if glob.is_empty() {
            return Err(format!("line {}: empty pattern", i + 1));
        }
        file.patterns.push(Pattern {
            glob: glob.to_string(),
            tag_cache,
        });
    }
    Ok(file)
}

/// `on`/`off` style booleans. Strict on purpose: a typoed value must not
/// silently mean "off".
fn parse_on_off(s: &str) -> Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        _ => Err(format!("must be on or off, got '{s}'")),
    }
}

/// `512`, `10M`, `1G` ... in bytes (binary units, like the sizes dupsize
/// prints).
pub fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (num, mult) = match s.as_bytes().last() {
        Some(b'k' | b'K') => (&s[..s.len() - 1], 1024u64),
        Some(b'm' | b'M') => (&s[..s.len() - 1], 1024 * 1024),
        Some(b'g' | b'G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| format!("must be a number like 100M, got '{s}'"))?;
    Ok(n.saturating_mul(mult))
}

/// Where the patterns file lives: $XDG_CONFIG_HOME/dupsize/ignore-patterns.
pub fn patterns_path() -> Option<PathBuf> {
    dirs::config_dir().map(|c| c.join("dupsize").join("ignore-patterns"))
}

/// A marker we intend to write.
#[derive(Debug)]
pub struct Planned {
    pub dir: PathBuf,
    pub tag_cache: bool,
}

#[derive(Debug, Default)]
pub struct PlanResult {
    /// Directories to mark, sorted by path. The walk root is never in it.
    pub planned: Vec<Planned>,
    /// Dirs we could not read. Never fatal.
    pub warnings: Vec<PathBuf>,
}

/// Full tag-file content: the spec signature plus a pointer back to it.
fn cachedir_tag() -> String {
    let mut s = String::from(CACHEDIR_SIGNATURE);
    s.push_str("\n# This file is a cache directory tag created by dupsize.\n");
    s.push_str("# For information about cache directory tags, see:\n");
    s.push_str("#\thttp://www.brynosaurus.com/cachedir/\n");
    s
}

fn has_marker(dir: &Path) -> bool {
    MARKERS
        .iter()
        .any(|m| fs::symlink_metadata(dir.join(m)).is_ok())
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| md.is_dir())
}

/// Which pattern matches this directory name, if any. First match wins,
/// so file order is meaningful.
fn match_name(name: &str, patterns: &[Pattern]) -> Option<bool> {
    patterns
        .iter()
        .find(|p| glob_match(&p.glob, name))
        .map(|p| p.tag_cache)
}

/// Which directories ripgrep's walker yields when gitignore rules are
/// honored: every directory that is not fully ignored. Absence from the
/// set means git ignores the directory completely, and git never descends
/// into an ignored dir, so everything below it is ignored too.
struct GitOracle {
    yielded: HashSet<PathBuf>,
}

impl GitOracle {
    fn collect(root: &Path) -> GitOracle {
        let mut yielded = HashSet::new();
        let walker = ignore::WalkBuilder::new(root)
            // Walk hidden dirs; that is where the junk lives.
            .hidden(false)
            // Gitignore semantics only, no ripgrep-specific .ignore files.
            .ignore(false)
            .git_ignore(true)
            .git_exclude(true)
            .git_global(true)
            // Patterns apply only inside git repos, like git itself.
            .require_git(true)
            .parents(true)
            .follow_links(false)
            .build();
        for entry in walker {
            match entry {
                Ok(e) => {
                    if e.file_type().is_some_and(|t| t.is_dir()) {
                        yielded.insert(e.into_path());
                    }
                }
                // Unreadable dirs land in the set too: they must never be
                // mistaken for ignored ones.
                Err(e) => {
                    if let Some(p) = error_path(&e) {
                        yielded.insert(p.to_path_buf());
                    }
                }
            }
        }
        GitOracle { yielded }
    }

    fn is_ignored(&self, dir: &Path) -> bool {
        !self.yielded.contains(dir)
    }
}

/// Extract a file path from a walker error, through the wrapper variants.
/// Unreadable directories arrive this way; the oracle must treat them as
/// yielded, never as ignored.
fn error_path(err: &ignore::Error) -> Option<&Path> {
    use ignore::Error::{Loop, Partial, WithDepth, WithLineNumber, WithPath};
    match err {
        WithPath { path, .. } => Some(path.as_path()),
        Loop { child, .. } => Some(child.as_path()),
        WithLineNumber { err, .. } | WithDepth { err, .. } => error_path(err),
        Partial(errors) => errors.iter().find_map(error_path),
        _ => None,
    }
}

pub fn plan(root: &Path, rules: &Rules, file: &PatternFile) -> PlanResult {
    let mut res = PlanResult::default();
    // The root itself is never a candidate. If it already holds a marker,
    // the backup prunes everything below it and there is nothing to do.
    if has_marker(root) {
        return res;
    }
    let oracle = file.gitignore.then(|| GitOracle::collect(root));
    visit(root, rules, file, oracle.as_ref(), true, &mut res);
    res.planned.sort_by(|a, b| a.dir.cmp(&b.dir));
    res
}

/// `size_ok` is false below a gitignored directory that stayed under the
/// floor: every descendant is ignored too, but no subtree can hold more
/// than its ignored ancestor did, so sizing them all is pointless. Name
/// patterns still apply below.
fn visit(
    dir: &Path,
    rules: &Rules,
    file: &PatternFile,
    oracle: Option<&GitOracle>,
    size_ok: bool,
    res: &mut PlanResult,
) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => {
            res.warnings.push(dir.to_path_buf());
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Excluded dirs never reach the backup; a marker there is noise.
        if rules.is_excluded(&path) {
            continue;
        }
        // Symlinks are never followed, like everywhere else in dupsize.
        if !is_real_dir(&path) || has_marker(&path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(tag_cache) = match_name(&name, &file.patterns) {
            res.planned.push(Planned {
                dir: path,
                tag_cache,
            });
            // No descent: once marked, the contents do not matter.
        } else if size_ok && oracle.is_some_and(|o| o.is_ignored(&path)) {
            // Git fully ignores this dir, but the backup still reads it.
            // Only worth a marker if it actually holds data: the size is
            // what the backup would gain without it.
            let size = walker::walk(
                &path,
                rules,
                WalkOptions {
                    apparent_size: false,
                    honor_markers: true,
                },
            )
            .root
            .total();
            if size >= file.gitignore_min {
                res.planned.push(Planned {
                    dir: path,
                    tag_cache: false,
                });
                // No descent: the whole dir is ignored and marked.
            } else {
                visit(&path, rules, file, oracle, false, res);
            }
        } else {
            visit(&path, rules, file, oracle, size_ok, res);
        }
    }
}

/// Write the planned markers. Stops at the first failure with the file
/// that could not be written; earlier writes stay, and re-running the
/// dry-run + apply finishes the job (both are idempotent).
pub fn apply(planned: &[Planned]) -> Result<(), String> {
    for p in planned {
        let name = if p.tag_cache {
            "CACHEDIR.TAG"
        } else {
            ".deja-dup-ignore"
        };
        let file = p.dir.join(name);
        let content = if p.tag_cache {
            cachedir_tag()
        } else {
            String::new()
        };
        fs::write(&file, content)
            .map_err(|e| format!("could not write {}: {e}", file.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comments_blanks_and_suffixes() {
        let file = parse_file("# comment\n\n  node_modules  \n*cache* -> CACHEDIR.TAG\n").unwrap();
        assert_eq!(
            file.patterns,
            vec![
                Pattern {
                    glob: "node_modules".into(),
                    tag_cache: false
                },
                Pattern {
                    glob: "*cache*".into(),
                    tag_cache: true
                },
            ]
        );
        assert!(!file.gitignore);
    }

    #[test]
    fn rejects_unknown_marker_and_empty_pattern() {
        assert!(parse_file("x -> BOGUS").is_err());
        assert!(parse_file("-> CACHEDIR.TAG").is_err());
    }

    #[test]
    fn parses_and_validates_settings() {
        let file = parse_file("gitignore = on\ngitignore-min = 10M\n").unwrap();
        assert!(file.gitignore);
        assert_eq!(file.gitignore_min, 10 * 1024 * 1024);
        assert!(file.patterns.is_empty());

        assert_eq!(
            parse_file("gitignore-min = 1G").unwrap().gitignore_min,
            1 << 30
        );
        assert_eq!(
            parse_file("gitignore-min = 512").unwrap().gitignore_min,
            512
        );
        // defaults: off, 100 MiB
        let d = parse_file("").unwrap();
        assert!(!d.gitignore);
        assert_eq!(d.gitignore_min, DEFAULT_GITIGNORE_MIN);

        assert!(parse_file("gitignore = maybe").is_err());
        assert!(parse_file("gitignore-min = 10X").is_err());
        assert!(parse_file("bogus = 1").is_err());
    }

    #[test]
    fn default_patterns_parse_clean() {
        let file = parse_file(DEFAULT_PATTERNS).unwrap();
        assert!(!file.patterns.is_empty());
        // gitignore-aware marking is opt-in: the shipped file has it off
        assert!(!file.gitignore);
    }

    fn write_file(path: &Path, bytes: usize) {
        fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    /// A walk root deliberately named to match a pattern, with one of
    /// everything interesting under it.
    fn fixture(root: &Path) -> Rules {
        for d in [
            "proj/node_modules/dep",
            "proj/.venv/lib",
            "proj/src",
            "cache/v1",
            "marked/node_modules",
            "excluded/node_modules",
        ] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        write_file(&root.join("proj/node_modules/dep/blob.bin"), 100);
        write_file(&root.join("proj/src/main.rs"), 10);
        write_file(&root.join("cache/v1/blob.bin"), 200);
        write_file(&root.join("marked/.deja-dup-ignore"), 0);
        write_file(&root.join("marked/node_modules/blob.bin"), 50);
        write_file(&root.join("excluded/node_modules/blob.bin"), 50);

        Rules {
            roots: vec![root.to_path_buf()],
            literals: vec![root.join("excluded")],
            dead: vec![],
            builtins: vec![],
        }
    }

    #[test]
    fn plans_junk_but_not_root_marked_or_excluded() {
        let tmp = tempfile::tempdir().unwrap();
        // The root itself is named "build" and matches a pattern:
        // it must still never be marked.
        let root = tmp.path().join("build");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let rules = fixture(&root);
        let res = plan(&root, &rules, &parse_file(DEFAULT_PATTERNS).unwrap());
        assert_eq!(res.planned.len(), 3, "planned: {:?}", res.planned);
        assert!(res
            .planned
            .iter()
            .any(|p| p.dir == root.join("proj/node_modules") && !p.tag_cache));
        assert!(res
            .planned
            .iter()
            .any(|p| p.dir == root.join("proj/.venv") && !p.tag_cache));
        // the exact-name cache pattern picks the tag kind
        assert!(res
            .planned
            .iter()
            .any(|p| p.dir == root.join("cache") && p.tag_cache));
        // root, already-marked subtrees and excluded dirs stay untouched
        for absent in [
            root.clone(),
            root.join("marked/node_modules"),
            root.join("excluded/node_modules"),
        ] {
            assert!(!res.planned.iter().any(|p| p.dir == absent), "{absent:?}");
        }
    }

    #[test]
    fn apply_writes_spec_signature_and_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("build");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let rules = fixture(&root);
        let res = plan(&root, &rules, &parse_file(DEFAULT_PATTERNS).unwrap());
        apply(&res.planned).unwrap();

        let tag = fs::read_to_string(root.join("cache/CACHEDIR.TAG")).unwrap();
        assert!(tag.starts_with(CACHEDIR_SIGNATURE));
        assert!(root.join("proj/node_modules/.deja-dup-ignore").exists());

        // Second run has nothing left to do.
        assert!(plan(&root, &rules, &parse_file(DEFAULT_PATTERNS).unwrap())
            .planned
            .is_empty());
    }

    /// A git repo with a .gitignore: data/ (big), tiny/ (small) and done/
    /// (ignored but already marked) are fully ignored; logs/ merely holds
    /// an ignored file.
    fn git_fixture(root: &Path, repo: bool) -> Rules {
        if repo {
            // The ignore crate treats a bare .git directory as a repo,
            // so tests do not need a real git init.
            fs::create_dir_all(root.join(".git")).unwrap();
        }
        fs::write(root.join(".gitignore"), "data/\ntiny/\ndone/\n*.log\n").unwrap();
        for d in ["data", "tiny", "logs", "done"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        // 64 KiB of data clears the 16 KiB floor on any filesystem
        write_file(&root.join("data/blob.bin"), 65536);
        // a 10-byte file stays under it even where blocks round up
        // to a full page (tmpfs)
        write_file(&root.join("tiny/x.bin"), 10);
        write_file(&root.join("logs/a.log"), 8192);
        write_file(&root.join("done/.deja-dup-ignore"), 0);

        Rules {
            roots: vec![root.to_path_buf()],
            ..Default::default()
        }
    }

    fn git_file(min: u64) -> PatternFile {
        PatternFile {
            patterns: Vec::new(),
            gitignore: true,
            gitignore_min: min,
        }
    }

    #[test]
    fn gitignore_marks_big_fully_ignored_dirs_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let rules = git_fixture(&root, true);
        let res = plan(&root, &rules, &git_file(16384));

        // exactly one marker: data/, above the floor and fully ignored.
        // tiny/ is under the floor, logs/ is only partially ignored and
        // done/ already holds a marker.
        assert_eq!(res.planned.len(), 1, "planned: {:?}", res.planned);
        assert_eq!(res.planned[0].dir, root.join("data"));
        assert!(!res.planned[0].tag_cache);
    }

    #[test]
    fn gitignore_respects_floor_repo_and_opt_in() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();

        // repo, but the floor sits above the data size: nothing to mark
        let rules = git_fixture(&root, true);
        assert!(plan(&root, &rules, &git_file(1 << 20)).planned.is_empty());

        // same tree, gitignore disabled: nothing to mark
        let off = PatternFile {
            gitignore: false,
            ..git_file(16384)
        };
        assert!(plan(&root, &rules, &off).planned.is_empty());

        // not a repo: gitignore rules are inert, nothing to mark
        let tmp2 = tempfile::tempdir().unwrap();
        let root2 = tmp2.path().canonicalize().unwrap();
        let rules2 = git_fixture(&root2, false);
        assert!(plan(&root2, &rules2, &git_file(16384)).planned.is_empty());
    }
}
