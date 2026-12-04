//! The walker: one sequential traversal that mirrors what a Deja Dup (restic)
//! backup would actually read, aggregating per-directory totals.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::rules::{Rules, MARKERS};

#[derive(Debug, Clone, Copy)]
pub struct WalkOptions {
    /// Count st_size instead of st_blocks*512 (du parity is block-based).
    pub apparent_size: bool,
    /// Honor .deja-dup-ignore / CACHEDIR.TAG. false = "savings without
    /// markers" mode (milestone 2).
    pub honor_markers: bool,
}

impl Default for WalkOptions {
    fn default() -> Self {
        Self {
            apparent_size: false,
            honor_markers: true,
        }
    }
}

#[derive(Debug, Default)]
pub struct DirNode {
    pub path: PathBuf,
    /// Bytes of files directly inside this dir (or, when marker-pruned,
    /// just the marker file, like restic keeps the dir + marker only).
    pub files_bytes: u64,
    /// True if this dir's contents were pruned by a marker file.
    pub marker_pruned: bool,
    pub children: Vec<DirNode>,
}

impl DirNode {
    pub fn total(&self) -> u64 {
        self.files_bytes + self.children.iter().map(DirNode::total).sum::<u64>()
    }
}

#[derive(Debug, Default)]
pub struct WalkResult {
    pub root: DirNode,
    /// Dirs we could not read (EACCES etc.). Counted as 0, reported, never
    /// fatal.
    pub warnings: Vec<PathBuf>,
}

fn size_of(md: &fs::Metadata, opts: WalkOptions) -> u64 {
    if opts.apparent_size {
        md.size()
    } else {
        md.blocks() * 512
    }
}

pub fn walk(root: &Path, rules: &Rules, opts: WalkOptions) -> WalkResult {
    let mut warnings = Vec::new();
    // Like restic: excludes never apply to a source passed explicitly, so the
    // root node itself is never checked. Its children are checked normally.
    let root_node = walk_dir(root, rules, opts, &mut warnings);
    WalkResult {
        root: root_node,
        warnings,
    }
}

fn walk_dir(dir: &Path, rules: &Rules, opts: WalkOptions, warnings: &mut Vec<PathBuf>) -> DirNode {
    let mut node = DirNode {
        path: dir.to_path_buf(),
        ..Default::default()
    };

    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => {
            warnings.push(dir.to_path_buf());
            return node;
        }
    };

    // First pass: names only, to detect marker files before doing any stats.
    let mut names: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        names.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
        ));
    }

    if opts.honor_markers {
        if let Some((_, marker_path)) = names
            .iter()
            .find(|(name, _)| MARKERS.contains(&name.as_str()))
        {
            // Contents excluded; the dir itself survives with the marker.
            node.marker_pruned = true;
            if let Ok(md) = fs::symlink_metadata(marker_path) {
                node.files_bytes = size_of(&md, opts);
            }
            return node;
        }
    }

    // Second pass: classify and recurse.
    let mut files_bytes = 0u64;
    for (_, path) in &names {
        if rules.is_excluded(path) {
            continue;
        }
        let md = match fs::symlink_metadata(path) {
            Ok(md) => md,
            Err(_) => continue,
        };
        if md.is_dir() {
            let child = walk_dir(path, rules, opts, warnings);
            node.children.push(child);
        } else {
            // Files and symlinks: symlinks are never followed, counted as
            // their own inode's blocks (~0), like du and restic.
            files_bytes += size_of(&md, opts);
        }
    }
    node.files_bytes = files_bytes;
    node
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_file(path: &Path, bytes: usize) {
        fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    fn fixture(root: &Path) -> Rules {
        fs::create_dir_all(root.join("b")).unwrap();
        fs::create_dir_all(root.join(".cache")).unwrap();
        fs::create_dir_all(root.join("c/junk")).unwrap();
        fs::create_dir_all(root.join("c/ok")).unwrap();

        write_file(&root.join("a.txt"), 100);
        // marker dir: contents pruned, marker kept
        write_file(&root.join("b/.deja-dup-ignore"), 0);
        write_file(&root.join("b/data.txt"), 500);
        // builtin-excluded
        write_file(&root.join(".cache/x.bin"), 200);
        // literal-excluded
        write_file(&root.join("c/junk/x.bin"), 300);
        write_file(&root.join("c/ok/x.bin"), 50);

        Rules {
            roots: vec![root.to_path_buf()],
            literals: vec![root.join("c/junk")],
            dead: vec![],
            builtins: vec![format!("{}/.cache", root.to_string_lossy())],
        }
    }

    fn walk_root(root: &Path, rules: &Rules, markers: bool) -> u64 {
        walk(
            root,
            rules,
            WalkOptions {
                apparent_size: true,
                honor_markers: markers,
            },
        )
        .root
        .total()
    }

    #[test]
    fn mirrors_backup_semantics() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let rules = fixture(&root);

        // a.txt(100) + marker file(0) + c/ok(50); b, .cache, c/junk pruned
        assert_eq!(walk_root(&root, &rules, true), 150);

        // Without markers honored, b/data.txt comes back.
        assert_eq!(walk_root(&root, &rules, false), 650);
    }

    #[test]
    fn marker_dir_survives_with_only_the_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let rules = fixture(&root);

        let res = walk(
            &root,
            &rules,
            WalkOptions {
                apparent_size: true,
                honor_markers: true,
            },
        );
        let b = res
            .root
            .children
            .iter()
            .find(|c| c.path.ends_with("b"))
            .unwrap();
        assert!(b.marker_pruned);
        assert_eq!(b.total(), 0); // empty marker file
        assert!(b.children.is_empty());
    }

    #[test]
    fn warns_on_unreadable_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let rules = Rules {
            roots: vec![root.to_path_buf()],
            ..Default::default()
        };
        fs::create_dir_all(root.join("locked")).unwrap();
        write_file(&root.join("locked/x"), 10);
        write_file(&root.join("a.txt"), 20);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        }
        let res = walk(
            &root,
            &rules,
            WalkOptions {
                apparent_size: true,
                ..Default::default()
            },
        );
        assert_eq!(res.root.total(), 20);
        assert_eq!(res.warnings.len(), 1);
        assert!(res.warnings[0].ends_with("locked"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn savings_is_marker_dir_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let rules = fixture(&root);
        let with = walk(
            &root,
            &rules,
            WalkOptions {
                apparent_size: true,
                honor_markers: true,
            },
        );
        let without = walk(
            &root,
            &rules,
            WalkOptions {
                apparent_size: true,
                honor_markers: false,
            },
        );
        // exactly the contents of the marker dir (b/data.txt)
        assert_eq!(without.root.total() - with.root.total(), 500);
    }

    #[test]
    fn symlink_never_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let rules = Rules {
            roots: vec![root.to_path_buf()],
            ..Default::default()
        };
        fs::create_dir_all(root.join("real")).unwrap();
        write_file(&root.join("real/big.bin"), 1000);
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();

        let total = walk(
            &root,
            &rules,
            WalkOptions {
                apparent_size: true,
                ..Default::default()
            },
        )
        .root
        .total();
        // counted once via real/; the symlink itself contributes its own
        // inode's apparent size (the target path length)
        let link_size = fs::symlink_metadata(root.join("link")).unwrap().size();
        assert_eq!(total, 1000 + link_size);
    }
}
