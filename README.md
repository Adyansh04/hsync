# hsync

Two-way sync of chosen folders between two Linux machines over SSH. You see every
change on both sides and decide what gets copied. Nothing runs in the background.

![hsync showing the changes of three folders](docs/overview.png)

## Features

- Shows what differs on both machines as a folder tree, with text diffs.
- Suggests a direction per file: the side that changed since the last sync, else the newer one.
- Flags conflicts (changed on both sides) and deletions, and never preselects them.
- Backs up every file it replaces or deletes.
- Stops if a file changes between the scan and the copy.
- Tries several SSH routes in order, e.g. a direct cable first, then Wi-Fi.
- Skips build output and caches: `node_modules`, `target`, `.venv`, `.git`, ...

## Quick start

```sh
cd ~/projects/website
hsync .
```

The first time, this starts tracking the folder. Each file then shows a mark and a direction:

| Mark | Meaning |
| --- | --- |
| `[x]` / `[ ]` | will sync / skipped |
| `→` / `←` | copy to the other machine / from it |
| `✗ here`, `✗ there` | delete on this machine / the other one |
| `[!]` | can't sync: a file on one machine, a folder on the other |

Adjust what you need, press **`s`** to review, then **`y`** to sync.

## Examples

### Sync one project

```sh
cd ~/projects/website && hsync .
```

`hsync .` works anywhere: in a tracked folder, in a subfolder of one, or in a parent
folder, where it opens every tracked folder inside it. Plain `hsync` opens everything.

### Take everything from the other machine

Press **`<`** to set every file shown to "copy from the other machine", then **`s`**, **`y`**.
Files that only exist on this machine are unselected, so they stay where they are.
**`>`** does the opposite. To apply it to one folder only, put the cursor on the
folder and press **`←`** or **`→`**.

### Resolve a conflict

`CONFLICT` means the file changed on both machines. Press **`Enter`** to see the diff,
then **`←`** or **`→`** to choose which copy wins. The other one goes to the backups.

![diff of a conflicting file](docs/diff.png)

### Apply a deletion

`deleted there` means you deleted the file on the other machine since the last sync. It is
proposed (`✗ here`) but not selected: press **`space`** to delete it here too, or **`→`**
to copy it back to the other machine instead. **`x`** deletes a file that exists on one side only.

![confirm dialog before syncing](docs/confirm.png)

### Add folders from either machine

Press **`a`** in the list of tracked folders. **`Tab`** switches between the machines, so you
can add a folder that so far exists only on the other one. Mark with **`space`**, add with **`a`**.

![folder browser on the other machine](docs/browser.png)

### Check without changing anything

```console
$ hsync status ~/demo
desktop <-> laptop via cable (laptop-eth)

demo: 9 change(s)
  [x] ->       changed here   demo/notes.md
  [x] <-       changed there  demo/thesis/chapters/03-results.md
  [x] <-       new there      demo/thesis/figures/ablation.png
  [ ] <-       CONFLICT       demo/website/README.md
  [x] <-       new there      demo/website/public/favicon.ico
  [ ] rm-here  deleted there  demo/website/src/api.js
  [x] ->       changed here   demo/website/src/app.js
  [x] ->       new here       demo/website/src/router.js
  [x] <-       changed there  demo/website/src/styles.css
```

### See past syncs and undo one

```console
$ hsync log 1
2026-12-08 23:07:12 desktop <-> laptop (cable): pushed 3, pulled 5, removed 1 here / 0 there, 207.0 KB; backups: ~/.local/share/hsync/backups/20261208-230712
    push     demo/notes.md
    pull     demo/thesis/chapters/03-results.md
    rm-here  demo/website/src/api.js
    ...
```

Each replaced or deleted file is in that backup folder, under its original path, on the
machine where it was replaced or deleted. Copy it back to undo.

### Track and untrack from the shell

```sh
hsync add ~/thesis notes.md   # paths are relative to the current folder
hsync rm thesis               # stops tracking; files are not touched
```

## Keys

| Key | Action |
| --- | --- |
| `↑` `↓` `PgUp` `PgDn` | move |
| `Tab` | switch between the tracked list and the changes |
| `space` | select / unselect a file, or everything in a folder |
| `→` `←` | copy to the other machine / from it |
| `>` `<` | the same for everything shown |
| `x` | delete a file that exists on one machine only |
| `u` | back to the suggestion |
| `a` | add folders (tracked list), or select all shown (changes) |
| `Enter` | fold a folder, or show a file's diff |
| `f` `/` | filter (selected, push, pull, deletions, conflicts), search |
| `r` `R` | rescan this folder / all |
| `s` | review and sync |
| `?` `q` | help, quit |

## Install

Both machines need `rsync`, GNU `find` and key-based SSH to each other.

```sh
cargo build --release
install -m 755 target/release/hsync ~/.local/bin/
```

Do the same on the other machine, or run `./deploy.sh <ssh-alias>` to build and install on both.

The first run creates `~/.config/hsync/config.json`. On each machine, list the other
machine's SSH aliases under this machine's hostname:

```json
{
  "peers": { "desktop": [{ "alias": "laptop-eth", "label": "cable" }, { "alias": "laptop", "label": "Wi-Fi" }] },
  "names": { "desktop": "desktop", "laptop": "laptop" }
}
```

The same file holds `exclude_dirs`, `diff_max_bytes` and `hash_max_bytes`.

## How it works

Both machines are listed in parallel over one SSH connection. Files with the same size and
modification time count as equal, as in rsync. If the size matches but the time doesn't,
checksums decide. After each sync, both machines save what they had
(`~/.local/share/hsync/state.json`), so the next scan can tell which side changed or deleted
a file. Copies are made with `rsync`. Replaced and deleted files go to
`~/.local/share/hsync/backups/<time>/`.

**Not synced:** empty folders, file ownership, hard links, and names that aren't valid UTF-8.

## License

MIT
