# dupsize

What would my Déjà Dup backup actually contain?

`du` lies to you about backups: it knows nothing about Deja Dup's exclude list,
its built-in ignores, or the `.deja-dup-ignore` / `CACHEDIR.TAG` marker files
that restic honors. dupsize walks your home with exactly the same rules a
backup run applies, so the number you see is the number you would back up.

## Install

    cargo build --release
    cp target/release/dupsize ~/.local/bin/

## Usage

    dupsize                    # how big would the next backup be (total)
    dupsize size -d 1          # du-style tree, one level deep
    dupsize size -d 2 -a       # two levels, hidden dirs included
    dupsize size ~/some/dir    # check an arbitrary subtree
    dupsize size --apparent-size  # st_size instead of disk blocks
    dupsize rules              # dump the effective exclusion rules

Planned: `savings` (space saved by markers), `ignore auto` (seed markers),
`check --json` (cron mode).

## Semantics (mirrors Deja Dup / restic exactly)

- User exclude-list entries are literal paths, read live from
  `org.gnome.DejaDup exclude-list`. Wildcard entries (`**`, `*.pyc`) are dead:
  Deja Dup silently ignores them, so dupsize reports them under `dupsize rules`
  and does not honor them either. The estimate must match reality.
- Built-in ignores are always applied (`~/.cache`, Electron `*/Cache` dirs,
  `~/.steam/root`, snap caches, ...).
- A directory containing `.deja-dup-ignore` or `CACHEDIR.TAG` is pruned:
  its contents are skipped, the dir itself counts only the marker file,
  exactly like restic's `--exclude-if-present` / `--exclude-caches`.
- Excludes never apply to the root you pass explicitly (restic semantics).
- `$TRASH`, `$DOWNLOAD` and friends are resolved via XDG user dirs.

## Known limitations

- The estimate is the size of a full fresh backup: restic's incremental dedup
  and compression between snapshots are not modeled.
- Sizes count `st_blocks * 512` like `du`. Directory inodes themselves are
  not counted (du does count them; ~4K per directory).
- Hardlinks are counted once per occurrence, like a single du traversal.
- `CACHEDIR.TAG` is detected by presence; restic also checks the file's
  signature. In practice every tool writes a valid signature.
- Cron/heads-up environments without a session bus cannot read gsettings yet;
  a rules snapshot fallback is planned.

## License

GPL-3.0-or-later
