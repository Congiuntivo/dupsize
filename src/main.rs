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
    Rules,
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

fn run(cmd: Cmd) -> Result<(), String> {
    match cmd {
        Cmd::Size {
            depth,
            all,
            apparent_size,
            path,
        } => {
            let rules = Rules::from_gsettings()?;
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
            let rules = Rules::from_gsettings()?;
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
            let rules = Rules::from_gsettings()?;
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
        Cmd::Rules => {
            let rules = Rules::from_gsettings()?;
            println!("source: gsettings (live)");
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
            println!("\nbuilt-in ignores:");
            for b in &rules.builtins {
                println!("  {b}");
            }
            Ok(())
        }
    }
}
