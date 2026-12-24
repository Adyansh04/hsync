# hsync

Two-way sync of chosen folders between two Linux machines over SSH. You see every
change on both sides and decide what gets copied. Nothing runs in the background.

![hsync showing the changes of three folders](docs/overview.png)

## Features

- Shows what differs on both machines as a folder tree, with text diffs.
- Syncs one file, one folder, one project or everything.
- Suggests a direction per file: the side that changed since the last sync, else the newer one.
- Merges files that changed on both machines: you pick what to keep, place by place.
- Never deletes anything or settles a conflict on its own.
- Backs up every file it replaces or deletes.
- Copies nothing if a file changed between the scan and the sync.
- Offers to fix permissions, e.g. for files that a container left behind as root.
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
| `[!]` | needs your decision, see [conflicts](#resolve-a-conflict) |
| `→` / `←` | copy to the other machine / from it |
| `⇄` | merged, goes to both machines |
| `✗ here`, `✗ there` | delete on this machine / the other one |

Adjust what you need, press **`s`** to review, then **`Enter`** to sync.

## Examples

### Sync one project

```sh
cd ~/projects/website && hsync .
```

`hsync .` works anywhere: in a tracked folder, in a subfolder of one, or in a parent
folder, where it opens every tracked folder inside it. Plain `hsync` opens everything.

### Sync only one file or folder

Put the cursor on it and press **`o`**. Everything else can wait, like a 2 GB recording
you don't need yet. **`s`** syncs what is marked in this tracked folder, **`S`** in all of
them, and **`↑`** **`↓`** switch between the three:

![choosing how much to sync](docs/sync.png)

To leave a single file out, unmark it with **`space`** and press **`s`**.

### Resolve a conflict

`CONFLICT` means the file changed on both machines. It stays out of every sync until you
decide. **`n`** jumps to the next conflict, **`Enter`** opens it:

![resolving a conflict place by place](docs/resolve.png)

- Edits in different places are already merged. You only see where both machines changed the
  same lines, or added lines in the same spot.
- **`1`** or **`2`** keeps one version, **`3`** or **`4`** both, **`5`** combines edits of different
  words. **`e`** opens the place in your editor. **`Enter`** takes the suggestion, if there is one.
- At the end you see the whole merged file. **`Enter`** accepts it, and the next sync writes it to
  both machines. Both old versions go to the backups.

To keep one version of the whole file, press **`→`** (this machine's) or **`←`** (the other's) in
the list instead. **`m`** merges any two versions that differ, conflict or not.

### Take everything from the other machine

Press **`<`** to set every file shown to "copy from the other machine", then **`s`**, **`Enter`**.
Files that only exist on this machine are unmarked, so they stay where they are.
**`>`** does the opposite. To apply it to one folder only, put the cursor on the
folder and press **`←`** or **`→`**.

### Apply a deletion

`deleted there` means you deleted the file on the other machine since the last sync. It is
proposed (`✗ here`) but not marked: press **`space`** to delete it here too, or **`→`**
to copy it back to the other machine instead. **`x`** deletes a file that exists on one side only.

### Sync files that belong to root

A container may leave files behind that you can't read, or folders you can't write to. hsync
syncs everything else, then lists what it has no access to, on either machine. Press **`p`** to make
those files yours and sync them too. `sudo` asks for your password itself; hsync never sees it.

### Add folders from either machine

Press **`a`** in the list of tracked folders. **`Tab`** switches between the machines, so you
can add a folder that so far exists only on the other one. Mark with **`space`**, add with **`a`**.

![folder browser on the other machine](docs/browser.png)

### Check without changing anything

```console
$ hsync status ~/demo
desktop <-> laptop via cable (laptop-eth)

demo: 10 change(s)
  [x] ->       changed here   demo/notes.md
  [x] <-       changed there  demo/thesis/chapters/03-results.md
  [x] ->       new here       demo/thesis/data/recording.bag
  [x] <-       new there      demo/thesis/figures/ablation.png
  [!] --       CONFLICT       demo/website/README.md
  [x] <-       new there      demo/website/public/favicon.ico
  [ ] rm-here  deleted there  demo/website/src/api.js
  [x] ->       changed here   demo/website/src/app.js
  [x] ->       new here       demo/website/src/router.js
  [x] <-       changed there  demo/website/src/styles.css
```

### See past syncs and undo one

```console
$ hsync log 1
2026-12-23 23:47:53 desktop <-> laptop (cable): pushed 2, pulled 2, merged 1, removed 1 here / 0 there, 1.7 KB; backups: ~/.local/share/hsync/backups/20261223-234753
    merge    demo/website/README.md
    pull     demo/website/public/favicon.ico
    rm-here  demo/website/src/api.js
    push     demo/website/src/app.js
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
| `o` | sync only the file or folder under the cursor |
| `s` `S` | sync what is marked in this tracked folder / in all of them |
| `Enter` | resolve a conflict, show a file's diff, or fold a folder |
| `n` | go to the next conflict |
| `space` | mark / unmark a file, or everything in a folder |
| `→` `←` | copy to the other machine / from it |
| `>` `<` | the same for everything shown |
| `x` | delete a file that exists on one machine only |
| `u` | back to the suggestion |
| `m` `d` | merge the two versions of a file / show their diff |
| `a` | add folders (tracked list), or mark everything shown (changes) |
| `f` `/` | filter (marked, push, pull, deletions, conflicts), search |
| `r` `R` | rescan this folder / all |
| `Esc` | stop a running sync; files already copied stay |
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

Synced text files up to 1 MB are also kept in `~/.local/share/hsync/base/`. When such a file
later changes on both machines, that copy tells which machine changed which line. Files only
you can read (mode 600) are not kept there.

**Not synced:** empty folders, file ownership, hard links, and names that aren't valid UTF-8.

## License

MIT
