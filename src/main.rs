//! dupsize: what would my Deja Dup backup actually contain?

mod markers;
mod render;
mod rules;
mod walker;

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use rules::Rules;

#[derive(Parser)]
#[command(
    name = "dupsize",
    version,
    about = "What would my Deja Dup backup actually contain?"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Estimated size of the next backup (default when no subcommand given)
    Size {
        /// Tree depth to show; 0 prints only the grand total
        #[arg(short, long, default_value_t = 0)]
        depth: u32,
        /// Include hidden directories in the tree
        #[arg(short, long)]
        all: bool,
        /// Count st_size instead of disk blocks (du counts blocks)
        #[arg(long)]
        apparent_size: bool,
        /// Walk this path instead of the Deja Dup include root
        path: Option<PathBuf>,
    },
    /// Show the effective exclusion rules Deja Dup will apply
    Rules {
        #[command(subcommand)]
        cmd: Option<RulesCmd>,
    },
    /// How much space the marker files save in the backup
    Savings {
        /// Tree depth for the per-dir savings list; 0 = summary only
        #[arg(short, long, default_value_t = 0)]
        depth: u32,
        /// Include hidden directories
        #[arg(short, long)]
        all: bool,
        /// Analyze this path instead of the Deja Dup include root
        path: Option<PathBuf>,
    },
    /// Write the default ignore-patterns file to the config directory
    Init {
        /// Overwrite an existing patterns file (your edits are lost)
        #[arg(long)]
        force: bool,
    },
    /// Manage the marker files Deja Dup and restic honor
    #[command(subcommand)]
    Ignore(IgnoreCmd),
    /// Cron mode: quiet backup estimate, JSON and threshold for scripts
    Check {
        /// Emit one machine-readable JSON object instead of a line
        #[arg(long)]
        json: bool,
        /// Exit non-zero if the estimate exceeds this size, e.g. 30G
        #[arg(long)]
        max: Option<String>,
    },
}

#[derive(Subcommand)]
enum RulesCmd {
    /// Persist the live gsettings rules as the cron fallback snapshot
    Snapshot,
}

#[derive(Subcommand)]
enum IgnoreCmd {
    /// Find junk directories and mark them for the backup to skip
    Auto {
        /// Write the markers; without this flag nothing is written
        #[arg(long)]
        apply: bool,
        /// Read patterns from this file instead of the default location
        #[arg(long)]
        patterns: Option<PathBuf>,
        /// Scan this path instead of the Deja Dup include root
        path: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    // Behave like a normal Unix tool when piped into `head`: die silently
    // on SIGPIPE instead of panicking on a closed stdout.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    let cmd = cli.command.unwrap_or(Cmd::Size {
        depth: 0,
        all: false,
        apparent_size: false,
        path: None,
    });
    match run(cmd) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dupsize: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Live gsettings, else the cron snapshot with a warning. Every reading
/// command goes through here so fallback behavior stays uniform.
fn load_rules() -> Result<(Rules, rules::Source), String> {
    let (rules, source) = Rules::load()?;
    if let rules::Source::Snapshot(p) = &source {
        eprintln!(
            "warning: gsettings unavailable, using rules snapshot from {} (refresh with 'dupsize rules snapshot')",
            p.display()
        );
    }
    Ok((rules, source))
}

fn run(cmd: Cmd) -> Result<(), String> {
    match cmd {
        Cmd::Size {
            depth,
            all,
            apparent_size,
            path,
        } => {
            let (rules, _source) = load_rules()?;
            let root = match (&path, rules.roots.first()) {
                (Some(p), _) => p.clone(),
                (None, Some(r)) => r.clone(),
                (None, None) => return Err("no include root and no path given".into()),
            };
            // Deja Dup supports multiple include roots; walk them all.
            let roots: Vec<PathBuf> = if path.is_some() {
                vec![root]
            } else {
                rules.roots.clone()
            };

            let opts = walker::WalkOptions {
                apparent_size,
                honor_markers: true,
            };

            let mut results = Vec::new();
            for r in &roots {
                if !r.is_dir() {
                    return Err(format!("{} is not a directory", r.display()));
                }
                results.push(walker::walk(r, &rules, opts));
            }

            if roots.len() == 1 {
                let res = &results[0];
                render::print_size(res, depth, all);
                for w in &res.warnings {
                    eprintln!("warning: could not read {}", w.display());
                }
            } else {
                let total: u64 = results.iter().map(|r| r.root.total()).sum();
                for (r, res) in roots.iter().zip(&results) {
                    println!("{}\t{}", render::human(res.root.total()), r.display());
                }
                println!("total\t{}", render::human(total));
                for res in &results {
                    for w in &res.warnings {
                        eprintln!("warning: could not read {}", w.display());
                    }
                }
            }
            Ok(())
        }
        Cmd::Savings { depth, all, path } => {
            let (rules, _source) = load_rules()?;
            let root = match (&path, rules.roots.first()) {
                (Some(p), _) => p.clone(),
                (None, Some(r)) => r.clone(),
                (None, None) => return Err("no include root and no path given".into()),
            };
            // Two walks: backup reality vs the no-markers world. Excludes
            // apply in both; only markers differ.
            let with = walker::walk(
                &root,
                &rules,
                walker::WalkOptions {
                    apparent_size: false,
                    honor_markers: true,
                },
            );
            let without = walker::walk(
                &root,
                &rules,
                walker::WalkOptions {
                    apparent_size: false,
                    honor_markers: false,
                },
            );
            render::print_savings(&with, &without, depth, all);
            for res in [&with, &without] {
                for w in &res.warnings {
                    eprintln!("warning: could not read {}", w.display());
                }
            }
            Ok(())
        }
        Cmd::Init { force } => {
            let path = markers::patterns_path()
                .ok_or_else(|| "could not determine the config directory".to_string())?;
            if path.exists() && !force {
                return Err(format!(
                    "{} already exists; edit it, or pass --force to overwrite",
                    path.display()
                ));
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
            }
            fs::write(&path, markers::DEFAULT_PATTERNS)
                .map_err(|e| format!("could not write {}: {e}", path.display()))?;
            println!("wrote {}", path.display());
            println!("edit it to taste, then check the plan with: dupsize ignore auto");
            // Cron has no session bus for gsettings; give it the rules
            // snapshot too. Refreshing is always safe: derived state,
            // not user content.
            match rules::write_snapshot() {
                Ok(p) => println!("wrote rules snapshot {}", p.display()),
                Err(e) => eprintln!(
                    "warning: rules snapshot not written ({e}); cron mode needs one, run 'dupsize rules snapshot' from your session"
                ),
            }
            Ok(())
        }
        Cmd::Ignore(IgnoreCmd::Auto {
            apply,
            patterns,
            path,
        }) => {
            let pfile = match patterns {
                Some(p) => p,
                None => markers::patterns_path()
                    .ok_or_else(|| "could not determine the config directory".to_string())?,
            };
            // No silent defaults when the action writes into the home:
            // the patterns file is explicit consent, created by the user.
            if !pfile.is_file() {
                return Err(format!(
                    "no patterns file at {}; run 'dupsize init'",
                    pfile.display()
                ));
            }
            let text = fs::read_to_string(&pfile)
                .map_err(|e| format!("could not read {}: {e}", pfile.display()))?;
            let file = markers::parse_file(&text)?;
            if file.patterns.is_empty() && !file.gitignore {
                return Err(format!(
                    "{} contains no patterns and gitignore is off",
                    pfile.display()
                ));
            }
            if file.gitignore {
                println!(
                    "gitignore-aware marking on (floor {})",
                    render::human(file.gitignore_min)
                );
            }
            let (rules, _source) = load_rules()?;
            let root = match (&path, rules.roots.first()) {
                (Some(p), _) => p.clone(),
                (None, Some(r)) => r.clone(),
                (None, None) => return Err("no include root and no path given".into()),
            };
            let res = markers::plan(&root, &rules, &file);
            if res.planned.is_empty() {
                println!("nothing to mark");
            } else {
                if apply {
                    markers::apply(&res.planned)?;
                    println!("marked {} directories:", res.planned.len());
                } else {
                    println!(
                        "dry run: {} directories would get markers (pass --apply to write)",
                        res.planned.len()
                    );
                }
                for p in &res.planned {
                    let kind = if p.tag_cache {
                        "CACHEDIR.TAG"
                    } else {
                        ".deja-dup-ignore"
                    };
                    println!("{kind:<16}{}", p.dir.display());
                }
            }
            for w in &res.warnings {
                eprintln!("warning: could not read {}", w.display());
            }
            Ok(())
        }
        Cmd::Check { json, max } => {
            let (rules, source) = Rules::load()?;
            let source_name = match &source {
                rules::Source::Live => "gsettings",
                rules::Source::Snapshot(p) => {
                    eprintln!(
                        "warning: gsettings unavailable, using rules snapshot from {} (refresh with 'dupsize rules snapshot')",
                        p.display()
                    );
                    "snapshot"
                }
            };
            // The whole point of cron mode: one quiet line, stable fields.
            let opts = walker::WalkOptions {
                apparent_size: false,
                honor_markers: true,
            };
            let mut total = 0u64;
            let mut warnings = 0usize;
            for r in &rules.roots {
                if !r.is_dir() {
                    return Err(format!("{} is not a directory", r.display()));
                }
                let res = walker::walk(r, &rules, opts);
                total += res.root.total();
                warnings += res.warnings.len();
            }
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "bytes": total,
                        "human": render::human(total),
                        "roots": rules.roots,
                        "warnings": warnings,
                        "source": source_name,
                    })
                );
            } else {
                println!(
                    "{} {} bytes, {warnings} unreadable dirs, source: {source_name}",
                    render::human(total),
                    total
                );
            }
            // The one anomaly cron should wake somebody for: growth.
            if let Some(m) = &max {
                let limit = markers::parse_size(m).map_err(|e| format!("--max: {e}"))?;
                if total > limit {
                    return Err(format!(
                        "backup estimate {} exceeds --max {m}",
                        render::human(total)
                    ));
                }
            }
            Ok(())
        }
        Cmd::Rules { cmd } => {
            match cmd {
                Some(RulesCmd::Snapshot) => {
                    let path = rules::write_snapshot()?;
                    println!("wrote rules snapshot to {}", path.display());
                    return Ok(());
                }
                None => {}
            }
            let (rules, source) = Rules::load()?;
            match &source {
                rules::Source::Live => println!("source: gsettings (live)"),
                rules::Source::Snapshot(p) => println!("source: snapshot ({})", p.display()),
            }
            println!("\ninclude roots:");
            for r in &rules.roots {
                println!("  {}", r.display());
            }
            println!("\nhonored excludes (literal paths):");
            for l in &rules.literals {
                println!("  {}", l.display());
            }
            println!("\ndead excludes (wildcards; Deja Dup ignores them too):");
            for d in &rules.dead {
                println!("  {d}");
            }
            if !rules.dead.is_empty() {
                println!();
                println!("hint: wildcard entries never take effect in Deja Dup, so these");
                println!("directories are being backed up right now. Mark them instead:");
                println!("  dupsize init          # write the patterns file, edit it to taste");
                println!("  dupsize ignore auto   # dry-run the marker plan, --apply to write");
            }
            println!("\nbuilt-in ignores:");
            for b in &rules.builtins {
                println!("  {b}");
            }
            Ok(())
        }
    }
}
