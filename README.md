# dupsize

What would your [Déjà Dup](https://apps.gnome.org/DejaDup/) backup
_actually_ contain? How can I avoid having a ginormous `.venv` stuck
in my incremental backup?

dupsize answers both: the exact size of the next backup, and junk
directories kept out of it by placing `.deja-dup-ignore` /
`CACHEDIR.TAG` marker files that restic honors. And if you don't want
bad surprises, a cron job can spread those markers on a schedule, so
new junk gets ignored before it ever becomes one.

Inspired by [deja-dup-auto-ignore](https://github.com/upsuper/deja-dup-auto-ignore),
which seeds those marker files by hand; dupsize grew into measuring
and reporting on what they save you.

## Install

From crates.io:

```shell
cargo install dupsize
```

Or grab the prebuilt static binary from the
[releases](https://github.com/Congiuntivo/dupsize/releases) (x86_64 Linux):

```shell
curl -LO https://github.com/Congiuntivo/dupsize/releases/latest/download/dupsize-x86_64-unknown-linux-musl.tar.gz
tar xzf dupsize-x86_64-unknown-linux-musl.tar.gz
cp dupsize ~/.local/bin/
```

The release also ships a `checksums.txt` if you want to verify the
download (`sha256sum -c checksums.txt`).

Or build from source:

```shell
git clone https://github.com/Congiuntivo/dupsize
cd dupsize
cargo build --release
cp target/release/dupsize ~/.local/bin/
```

Either way, finish with a first run:

```shell
dupsize init   # first run: write the patterns file and rules snapshot
```

## Quick start

```shell
dupsize                      # the honest number: how big is the next backup?
dupsize rules                # what gets skipped, and which excludes never worked
dupsize savings              # what your markers are saving you today
dupsize init                # write the patterns file, then edit it to taste
dupsize ignore auto          # dry run: which junk dirs would get a marker?
dupsize ignore auto --apply  # write the markers
dupsize savings              # the same number again: the difference you just made
```

## Usage

```shell
dupsize size [-d N] [-a] [--apparent-size] [PATH]        # the estimate (default command)
dupsize savings [-d N] [-a] [PATH]                       # markers' effect, per directory
dupsize rules [snapshot]                                 # effective rules; snapshot persists them for cron
dupsize init [--force]                                   # write the default patterns file
dupsize ignore auto [--apply] [--patterns FILE] [PATH]   # plan or seed markers
dupsize check [--json] [--max SIZE]                      # one-line estimate for scripts
```

## Marking junk

`ignore auto` seeds the marker files that `savings` measures: it finds
junk directories by name (`node_modules`, `.venv`, `__pycache__`,
`target`, ...) and drops a marker in each, so the backup skips their
contents from then on. It errs on the careful side:

- **Configuration.** `init` creates the default config file. You can add/edit/remove some patterns if you'd like.
- **Dry run.** Only the plan is printed by default. Act with `--apply`
- **Idempotent.** Directories that already hold a marker are skipped.
- **Real tag signatures.** `CACHEDIR.TAG` files carry the canonical 43-byte header from the [cache directory tagging spec](https://bford.info/cachedir/spec.html), byte-identical to what uv writes.

Patterns live at `~/.config/dupsize/ignore-patterns`:
- one directory-name glob per line,
- comments with `#`,
- and `-> CACHEDIR.TAG` to tag a directory as a regenerable cache instead.
- First match wins, so order is meaningful.

### Gitignore-aware marking (opt-in)

Your ML project's `data/` sits in `.gitignore`, yet gigabytes of it flow
into every backup, because neither Deja Dup nor restic reads gitignore
files. Two lines in the patterns file close that gap:

```ini
gitignore = on
gitignore-min = 100M
```

Matching runs on the same engine ripgrep uses, so nested `.gitignore`
files, negations and `.git/info/exclude` behave exactly like git. Only
directories git ignores _completely_ become candidates, and only when
they hold at least `gitignore-min` of backup-visible data: gitignored
can still be precious (a `.env`, the only copy of a dataset), so small
ignored things stay backed up while giant regenerable blobs get pruned.

## Scheduled marking (cron)

To avoid big surprises and running out of backup space, put the marker
seeding on a schedule. Three steps with systemd user units:

1. Save the service unit at `~/.config/systemd/user/dupsize.service`
   (adjust the path if your dupsize lives elsewhere: `which dupsize`):

   ```ini
   [Unit]
   Description=dupsize marker seeding

   [Service]
   Type=oneshot
   # cargo install puts dupsize in ~/.cargo/bin
   ExecStart=%h/.cargo/bin/dupsize ignore auto --apply
   ```

2. Save the timer at `~/.config/systemd/user/dupsize.timer`. It is
   uptime-based rather than wall-clock: about three runs a week while
   the machine is actually on, so nothing depends on it being awake at
   any particular hour:

   ```ini
   [Unit]
   Description=dupsize marker seeding

   [Timer]
   # 168h / 3 = 56h between runs, counted from the last activation
   OnBootSec=15min
   OnUnitActiveSec=56h

   [Install]
   WantedBy=timers.target
   ```

3. Turn it on:

   ```shell
   systemctl --user enable --now dupsize.timer
   ```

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
- The walker is sequential; a cold full-home walk took ~9s on the machine dupsize was written for, and that felt like enough. Parallelism is the obvious upgrade if it ever stops being so.

## Contributing

Pull requests are welcome, whether a bug fix, a pattern idea, docs
polish, or a feature you think is missing. Two minutes of setup:

```shell
git config core.hooksPath .githooks   # turns on the shipped hooks
cargo test && cargo clippy            # should pass before a PR
```

The commit-msg hook keeps messages in conventional-commit style.

## License

GPL-3.0-or-later
