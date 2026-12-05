# dupsize

What would your Déjà Dup backup *actually* contain? `du` can't tell you: it knows nothing about Deja Dup's exclude list, its built-in ignores, or the `.deja-dup-ignore` / `CACHEDIR.TAG` marker files that restic honors. dupsize walks your home with exactly the same rules a backup run applies, so the number you see is the number you would back up.

On a real-world machine this makes a difference: the same laptop that `du` reports as ~85G of home directory is really a **19G backup**, because cargo puts a `CACHEDIR.TAG` in every `target/`, uv puts one in every `.venv`, and Deja Dup skips all of it.

Inspired by [deja-dup-auto-ignore](https://github.com/upsuper/deja-dup-auto-ignore), which seeds those marker files by hand; dupsize grew into measuring and reporting on what they save you.

## Install

    cargo build --release
    cp target/release/dupsize ~/.local/bin/

## Quick start

    dupsize                      # the honest number: how big is the next backup?
    dupsize rules | head -30     # what gets skipped, and which excludes never worked
    dupsize savings              # what your markers are saving you today
    dupsize init                 # write the patterns file, then edit it to taste
    dupsize ignore auto          # dry run: which junk dirs would get a marker?
    dupsize ignore auto --apply  # write the markers
    dupsize savings              # the same number again: the difference you just made

## Usage

    dupsize size [-d N] [-a] [--apparent-size] [PATH]   # the estimate (default command)
    dupsize savings [-d N] [-a] [PATH]                  # markers' effect, per directory
    dupsize rules [snapshot]                            # effective rules; snapshot persists them for cron
    dupsize init [--force]                              # write the default patterns file
    dupsize ignore auto [--apply] [--patterns FILE] [PATH]   # plan or seed markers
    dupsize check [--json] [--max SIZE]                 # one-line estimate for scripts

## Marking junk (init + ignore auto)

`ignore auto` seeds the marker files that `savings` measures: it finds
junk directories by name (`node_modules`, `.venv`, `__pycache__`,
`target`, ...) and drops a marker in each, so the backup skips their
contents from then on. It errs on the careful side:

- **Nothing is written without consent.** The patterns file is required,
  not silently defaulted: `dupsize init` writes it (refusing to overwrite
  unless `--force`), `ignore auto` without it tells you to run `init`.
- **Dry run by default.** The plan is printed first; only `--apply`
  writes. Review it: a marker means "never back this up again".
- **Idempotent.** Directories that already hold a marker are skipped and
  never descended into, so cargo's own `target/CACHEDIR.TAG` files are
  left alone.
- **Never the wrong targets.** The walk root is never marked, and
  directories already excluded by Deja Dup rules never get pointless
  markers.
- **Real tag signatures.** `CACHEDIR.TAG` files carry the canonical
  43-byte header from the [cache directory tagging spec](https://bford.info/cachedir/spec.html),
  byte-identical to what uv writes.

Patterns live at `~/.config/dupsize/ignore-patterns` (`$XDG_CONFIG_HOME`
honored): one directory-name glob per line, comments with `#`, and
`-> CACHEDIR.TAG` to tag a directory as a regenerable cache instead.
First match wins, so order is meaningful.

### Gitignore-aware marking (opt-in)

Your ML project's `data/` sits in `.gitignore`, yet gigabytes of it flow
into every backup, because neither Deja Dup nor restic reads gitignore
files. Two lines in the patterns file close that gap:

    gitignore = on
    gitignore-min = 100M

Matching runs on the same engine ripgrep uses, so nested `.gitignore`
files, negations and `.git/info/exclude` behave exactly like git. Only
directories git ignores *completely* become candidates, and only when
they hold at least `gitignore-min` of backup-visible data: gitignored
can still be precious (a `.env`, the only copy of a dataset), so small
ignored things stay backed up while giant regenerable blobs get pruned.

## Scheduled marking (cron)

The point of automation: junk never gets the chance to accumulate. Run
the seeding on a timer and every new `node_modules`, `venv` or ignored
dataset is marked within a week of appearing, so the backup stays
boring.

    # ~/.config/systemd/user/dupsize.service
    [Unit]
    Description=dupsize marker seeding

    [Service]
    Type=oneshot
    ExecStart=%h/.local/bin/dupsize ignore auto --apply

    # ~/.config/systemd/user/dupsize.timer
    [Unit]
    Description=weekly dupsize marker seeding

    [Timer]
    OnCalendar=weekly
    Persistent=true

    [Install]
    WantedBy=timers.target

    systemctl --user enable --now dupsize.timer

Every run logs what it marked to the journal
(`journalctl --user -u dupsize.service`), so even unattended there is
a paper trail.

One catch: cron has no session bus, so gsettings may be unreadable
when the timer fires. `dupsize init` also writes a rules snapshot
(`~/.config/dupsize/rules.json`) and every command falls back to it
with a warning; `dupsize rules snapshot` refreshes it after you edit
your Deja Dup settings. Nothing is guessed: without a snapshot the run
errors and says exactly what to run.

Unattended `--apply` stays your decision: it only writes markers for
the patterns in your own patterns file, and gitignore-aware marking
keeps its size floor even in the middle of the night.

## How it counts (mirrors Deja Dup / restic exactly)

- User exclude-list entries are literal paths, read live from `org.gnome.DejaDup exclude-list`. Wildcard entries (`**`, `*.pyc`) are dead: Deja Dup silently ignores them, so dupsize reports them and ignores them too. The estimate must match reality.
- Built-in ignores are always applied: `~/.cache`, Electron `*/Cache` dirs, `~/.steam/root`, snap caches, and friends.
- A directory containing `.deja-dup-ignore` or `CACHEDIR.TAG` is pruned to just the marker file, exactly like restic's `--exclude-if-present` / `--exclude-caches`.
- Excludes never apply to a root you pass explicitly (restic semantics). `$TRASH`, `$DOWNLOAD` and friends resolve via XDG user dirs.
- Sizes count `st_blocks * 512` like `du`; symlinks are never followed; unreadable dirs warn and move on.

## Limitations

- The estimate is for a full fresh backup; restic's incremental dedup and compression are not modeled.
- Directory inodes themselves are not counted (`du` counts them; roughly 4K per dir).
- `CACHEDIR.TAG` is detected by presence; restic also checks the file's signature. In practice every tool writes a valid one, and dupsize's own tags carry the real signature.
- `savings` analyzes the first include root (or the path you pass); setups with several include roots are rare.
- The walker is sequential; a cold full-home walk took ~9 s on the machine dupsize was written for, and that felt like enough. Parallelism is the obvious upgrade if it ever stops being so.

## License

GPL-3.0-or-later
