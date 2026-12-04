//! Rendering: du-style human sizes and the depth tree.

use crate::walker::{DirNode, WalkResult};

/// GNU du -h style: 0, 1.0K, 352K, 5.4G, 19G, 1.2T
pub fn human(bytes: u64) -> String {
    if bytes == 0 {
        return "0".into();
    }
    if bytes < 1024 {
        // du -h rounds a used block up; in apparent mode show exact bytes.
        return format!("{bytes}B");
    }
    const UNITS: [&str; 5] = ["K", "M", "G", "T", "P"];
    let mut size = bytes as f64 / 1024.0; // in KiB
    let mut unit = 0usize;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if size >= 10.0 {
        format!("{size:.0}{}", UNITS[unit])
    } else {
        format!("{size:.1}{}", UNITS[unit])
    }
}

/// depth 0 prints only the grand total; depth N prints the tree down N
/// levels from the root. Hidden dirs only with `all`.
pub fn print_size(res: &WalkResult, depth: u32, all: bool) {
    if depth == 0 {
        println!("{}", human(res.root.total()));
        return;
    }
    print_node(&res.root, 1, depth, all);
    println!("total\t{}", human(res.root.total()));
}

fn print_node(node: &DirNode, level: u32, max_level: u32, all: bool) {
    // Root-level files, as a pseudo-entry du -s would not show you.
    if level == 1 && node.files_bytes > 0 {
        println!(
            "{}\t{} (files)",
            human(node.files_bytes),
            node.path.display()
        );
    }

    let mut dirs: Vec<&DirNode> = node.children.iter().collect();
    dirs.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));

    for child in dirs {
        let name = child
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !all && name.starts_with('.') {
            continue;
        }
        println!("{}\t{}", human(child.total()), child.path.display());
        if level < max_level {
            print_node(child, level + 1, max_level, all);
        }
    }
}

/// Savings report: how much the marker files prune, per directory.
pub fn print_savings(with: &WalkResult, without: &WalkResult, depth: u32, all: bool) {
    println!("backup now:      {}", human(with.root.total()));
    println!("without markers: {}", human(without.root.total()));
    println!(
        "markers save:    {}",
        human(without.root.total().saturating_sub(with.root.total()))
    );
    if depth > 0 {
        println!();
        savings_node(&with.root, &without.root, 1, depth, all);
    }
}

fn savings_node(with: &DirNode, without: &DirNode, level: u32, max_level: u32, all: bool) {
    if level > max_level {
        return;
    }
    let mut pairs: Vec<(&DirNode, &DirNode)> = Vec::new();
    for wo in &without.children {
        if let Some(w) = with.children.iter().find(|c| c.path == wo.path) {
            pairs.push((w, wo));
        }
    }
    pairs.sort_by(|a, b| a.1.path.as_os_str().cmp(b.1.path.as_os_str()));
    for (w, wo) in pairs {
        let name = wo
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !all && name.starts_with('.') {
            continue;
        }
        let saved = wo.total().saturating_sub(w.total());
        if saved > 0 {
            println!("{}\t{}", human(saved), wo.path.display());
        }
        savings_node(w, wo, level + 1, max_level, all);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_matches_du_style() {
        assert_eq!(human(0), "0");
        assert_eq!(human(512), "512B");
        assert_eq!(human(4096), "4.0K");
        let kib = 1024u64;
        assert_eq!(human(352 * kib), "352K");
        assert_eq!(human(5_400_000_000), "5.0G"); // 5.4 GB decimal ~ 5.03 GiB
        assert_eq!(human(19 * kib * kib * kib), "19G");
        assert_eq!(human(44 * kib * kib * kib), "44G");
    }
}
