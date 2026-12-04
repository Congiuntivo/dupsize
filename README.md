# dupsize

What would your Déjà Dup backup *actually* contain? `du` can't tell you: it knows nothing about Deja Dup's exclude list, its built-in ignores, or the `.deja-dup-ignore` / `CACHEDIR.TAG` marker files that restic honors. dupsize walks your home with exactly the same rules a backup run applies, so the number you see is the number you would back up.

On a real-world machine this makes a difference: the same laptop that `du` reports as ~85G of home directory is really a **19G backup**, because cargo puts a `CACHEDIR.TAG` in every `target/`, uv puts one in every `.venv`, and Deja Dup skips all of it.

Inspired by [deja-dup-auto-ignore](https://github.com/upsuper/deja-dup-auto-ignore), which seeds those marker files by hand; dupsize grew into measuring and reporting on what they save you.

## Install

    cargo build --release
    cp target/release/dupsize ~/.local/bin/

## Usage

    dupsize                    # how big would the next backup be?
    dupsize size -d 1           # du-style tree, one level deep
    dupsize size -d 2 -a        # two levels, hidden dirs included
    dupsize size ~/some/dir     # check an arbitrary subtree
    dupsize size --apparent-size  # st_size instead of disk blocks
    dupsize rules               # the effective exclusion rules, incl. dead wildcards
    dupsize savings             # how much your marker files are saving you
    dupsize savings -d 1        # ...and where, per directory

Planned: `ignore auto` (seed markers, dry-run by default), `check --json` (cron mode).

## How it counts (mirrors Deja Dup / restic exactly)

- User exclude-list entries are literal paths, read live from `org.gnome.DejaDup exclude-list`. Wildcard entries (`**`, `*.pyc`) are dead: Deja Dup silently ignores them, so dupsize reports them and ignores them too. The estimate must match reality.
- Built-in ignores are always applied: `~/.cache`, Electron `*/Cache` dirs, `~/.steam/root`, snap caches, and friends.
- A directory containing `.deja-dup-ignore` or `CACHEDIR.TAG` is pruned to just the marker file, exactly like restic's `--exclude-if-present` / `--exclude-caches`.
- Excludes never apply to a root you pass explicitly (restic semantics). `$TRASH`, `$DOWNLOAD` and friends resolve via XDG user dirs.
- Sizes count `st_blocks * 512` like `du`; symlinks are never followed; unreadable dirs warn and move on.

## Limitations

- The estimate is for a full fresh backup; restic's incremental dedup and compression are not modeled.
- Directory inodes themselves are not counted (`du` counts them; roughly 4K per dir).
- `CACHEDIR.TAG` is detected by presence; restic also checks the file's signature. In practice every tool writes a valid one.

## License

GPL-3.0-or-later
