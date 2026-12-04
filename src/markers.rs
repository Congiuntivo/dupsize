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

use std::fs;
use std::path::{Path, PathBuf};

use crate::rules::{glob_match, Rules, MARKERS};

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
";

/// One line of the patterns file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    /// Glob matched against directory names (rules-engine syntax).
    pub glob: String,
    /// Write a spec-valid CACHEDIR.TAG instead of .deja-dup-ignore.
    pub tag_cache: bool,
}

pub fn parse_patterns(text: &str) -> Result<Vec<Pattern>, String> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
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
        out.push(Pattern {
            glob: glob.to_string(),
            tag_cache,
        });
    }
    Ok(out)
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

pub fn plan(root: &Path, rules: &Rules, patterns: &[Pattern]) -> PlanResult {
    let mut res = PlanResult::default();
    // The root itself is never a candidate. If it already holds a marker,
    // the backup prunes everything below it and there is nothing to do.
    if !has_marker(root) {
        visit(root, rules, patterns, &mut res);
    }
    res.planned.sort_by(|a, b| a.dir.cmp(&b.dir));
    res
}

fn visit(dir: &Path, rules: &Rules, patterns: &[Pattern], res: &mut PlanResult) {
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
        if let Some(tag_cache) = match_name(&name, patterns) {
            res.planned.push(Planned {
                dir: path,
                tag_cache,
            });
            // No descent: once marked, the contents do not matter.
        } else {
            visit(&path, rules, patterns, res);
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
        let pats =
            parse_patterns("# comment\n\n  node_modules  \n*cache* -> CACHEDIR.TAG\n").unwrap();
        assert_eq!(
            pats,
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
    }

    #[test]
    fn rejects_unknown_marker_and_empty_pattern() {
        assert!(parse_patterns("x -> BOGUS").is_err());
        assert!(parse_patterns("-> CACHEDIR.TAG").is_err());
    }

    #[test]
    fn default_patterns_parse_clean() {
        assert!(!parse_patterns(DEFAULT_PATTERNS).unwrap().is_empty());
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
        let pats = parse_patterns(DEFAULT_PATTERNS).unwrap();

        let res = plan(&root, &rules, &pats);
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
        let pats = parse_patterns(DEFAULT_PATTERNS).unwrap();

        let res = plan(&root, &rules, &pats);
        apply(&res.planned).unwrap();

        let tag = fs::read_to_string(root.join("cache/CACHEDIR.TAG")).unwrap();
        assert!(tag.starts_with(CACHEDIR_SIGNATURE));
        assert!(root.join("proj/node_modules/.deja-dup-ignore").exists());

        // Second run has nothing left to do.
        assert!(plan(&root, &rules, &pats).planned.is_empty());
    }
}
