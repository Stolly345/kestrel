# Kestrel — Everything's engine + Files' UX, for Linux

Target: Ubuntu 26.04 / GNOME / ext4. Rust. Ships as one `.deb`.
Scope (decided 2026-10-25): **all** Everything technical features + **all** Files UX features.
Index: whole system, root daemon, results filtered per caller. Local disks only in v1 (no SMB/NAS).

## Crates (cargo workspace)

| crate | binary | job |
|---|---|---|
| `kestrel-index` | lib | in-memory index, walker, query language, matcher, sort, live reconcile, wire protocol (`proto`, JSON lines) |
| `kestrel-indexd` | `kestrel-indexd` | root systemd service: fanotify live updates, socket server, permission filter, HTTP server |
| `ks` | `ks` | CLI client, `es.exe` equivalent |
| `kestrel` | `kestrel` | GTK4 + libadwaita app: search + file manager |

## Phases

### 1. Index core (`kestrel-index`) — DONE 2026-10-25
- Entry = `{name_off, parent: u32, size, mtime, mode, uid, gid, kind}`; names in one big arena (Everything-style, target <100 B/file).
- Parallel first scan with `jwalk`, one per mount, `-xdev`, skip pseudo-fs (proc, sys, dev, run, snap squashfs).
- Pre-sorted index arrays per column (name, path, size, mtime, ext) → instant re-sort.
- Query language (Everything syntax): words AND, `|` OR, `!` NOT, `"quotes"`, `*`/`?` wildcards, `regex:`, `case:`, `path:`, `ext:a;b`, `size:>1gb`, `dm:today|lastweek|2026-10`, `dc:`, `file:`, `folder:`, `parent:`, `depth:`, `dupe:`, `empty:`, plus macros (`audio:`, `video:`, `doc:`, `pic:`, `zip:`, `exe:`).
- Parallel match with `rayon`; streaming first N results.
- ~~Snapshot to disk~~ skipped: boot rescan is 2.4 s warm. Add if cold-boot scan proves slow.
- **Check:** unit tests for parser + matcher; bench on real `/` (target: full scan <10 s for ~2M files, query <50 ms).

### 2. Daemon (`kestrel-indexd`) — BUILT 2026-10-25, fanotify path awaiting root smoke test
- Excludes: `/etc/kestrel/excludes` (default `/timeshift`): 5.42M → 1.95M entries, 2.4 s, ~232 MB.
- `fanotify` `FAN_MARK_FILESYSTEM` + `FAN_REPORT_DFID_NAME` per local fs → create/delete/rename/modify applied live.
  - Overflow (`FAN_Q_OVERFLOW`) → rescan that subtree.
- Unix socket `/run/kestrel/sock`; `SO_PEERCRED` → caller uid + groups.
- **Permission filter:** a path is returned only if the caller could `stat` it: every ancestor dir needs `x` for caller (mode bits + POSIX ACLs read at index time). Default-deny on anything unreadable. This is the security boundary — gets its own tests.
- systemd unit, hardened (`ProtectHome=read-only`, `CapabilityBoundingSet=CAP_SYS_ADMIN CAP_DAC_READ_SEARCH`, `NoNewPrivileges`).
- Optional HTTP server (Everything "ETP/HTTP"), localhost-only by default, off by default.

### 3. CLI (`ks`) — DONE 2026-10-25
- `ks <query>` with `-n`, `-s/--sort`, `--json`, `-0`, `--size --dm` columns, exit 1 on no match. Good enough for `ks ext:pdf invoice | fzf`.

### 4. App shell (`kestrel`) — DONE 2026-10-25
- `AdwTabView` tabs (drag out to new window, pin, restore session).
- Dual pane (`GtkPaned`), each pane an independent tab set.
- Views: details (`GtkColumnView`, virtualized), grid, column/Miller.
- Omnibar: breadcrumb path ⇄ type a path ⇄ type a query (instant index search, Everything mode).
- Sidebar: places, drives, tags, recent, bookmarks.
- File ops through **GIO** (copy/move/trash/undo, progress) → gets archives, FTP/SFTP, SMB, MTP from GVfs for free.

### 5. Files-specific UX — DONE 2026-10-25
- Preview pane: images, text/code (syntax highlight), PDF (poppler), audio/video (gstreamer), markdown.
- Thumbnails: freedesktop thumbnail cache (`~/.cache/thumbnails`), shared with Nautilus.
- Git: branch in omnibar, per-file status column, (later) ahead/behind — `git2`.
- Color tags: stored in `user.chimera.tags` xattr; indexed by daemon → `tag:red` query.
- Command palette (Ctrl+Shift+P), all actions + keybindings.
- Properties dialog, open-with, terminal here, compress/extract.

### 6. Packaging — DONE 2026-10-25 (`target/debian/kestrel_0.1.0-1_amd64.deb`, 1.5 MB)
- `cargo-deb` on the workspace: binaries, `.desktop`, icon, systemd unit, `postinst` (create `/var/lib/kestrel`, enable service).
- Depends: `libgtk-4-1`, `libadwaita-1-0`, `libgit2`, `libpoppler-glib8`, gstreamer base.

### 7. Extras (Everything parity) — DONE 2026-10-25
- Content search (`content:`) — slow path, reads files, opt-in.
- Duplicate finder UI (`dupe:size;name`, then hash).
- Search history, saved filters, bookmarks of queries.

## Known ceilings (decide later)
- Network mounts: no fanotify events → not indexed in v1.
- ~~btrfs subvolumes untested~~: watched through the filesystem's top level since 0.9.42 (see below). A subvolume
  nested inside a mount (not mounted itself) is skipped like any other filesystem boundary. overlayfs: untested.
- fanotify needs kernel ≥5.9 (have 7.0).

## Needs Alex (sudo)
```
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev \
  libvte-2.91-gtk4-dev zlib1g-dev
```
(Checked 2026-10-26 with `readelf -d`: the binary needs only GTK4, libadwaita, VTE, GLib/Pango/
gdk-pixbuf/graphene and zlib; libgit2 is built in. The old list's libgit2/poppler/gstreamer -dev
packages were never used.)
Runtime, recommended, build and test-sample dependencies: README.md.

## As built (2026-10-25)
- Query extras: `content:` (permission-checked BEFORE reading, 64 MB cap), `dupe:` `sizedupe:` `namesizedupe:`,
  `depth:`, `empty:`, `parent:`, `under:`, `tag:`.
- HTTP: `kestrel-indexd --http 127.0.0.1:8899 --http-user alex` (searches as that user; root refused; no downloads).
  The packaged unit has `PrivateNetwork=yes` + `RestrictAddressFamilies=AF_UNIX`; enabling HTTP needs a drop-in
  (`systemctl edit kestrel-indexd`) clearing both and adding the flags to ExecStart.
- GUI saves state in `~/.config/kestrel/` (session.json, history, searches); bookmarks shared with Nautilus.
- Headless checks: `GDK_BACKEND=broadway BROADWAY_DISPLAY=:7 kestrel --screenshot out.png [--select NAME] [--action NAME[::target]] PATH`
  (run `gtk4-broadwayd :7` first; dialogs land in `out.png.dialog.png`).
- Tests: 41 as of 0.9.14 (`KESTREL_7ZZ=$PWD/packaging/7zip/7zz cargo test --workspace`), incl. all 70 archive
  formats. `scripts/smoke-live.sh` (run as yourself; sudo only for its test daemon) covers fanotify live updates.

## Known ceilings
- ~~ACLs ignored~~ — fixed in M4: directory ACLs read at scan time, file ACLs before `content:` reads.
- Moved folders are removed + rescanned (no FAN_RENAME pairing).
- ~~ASCII-only case folding~~ — Unicode lowercasing since M4 (ß is not folded to ss); non-UTF-8 names shown lossy.
- No syntax highlighting in text preview (install `libgtksourceview-5-dev` to add it); no custom tag names.
- ~~No conflict dialog~~ — Skip / Keep Both / Replace since 0.4.0 (also for extract since 0.9.10); a failed item
  no longer stops a batch (0.9.13).
- Not click-tested since 0.9.10: Broadway can't run inside the Claude sandbox (unix sockets blocked).

## Heimdall-inspired search (2026-11-03, branch `heimdall-features`)
Ideas from [Heimdall](https://github.com/Kryzern/Heimdall), a Windows launcher with the same arena-of-names engine.
- **`Sort::Relevance` (Best Match)**, `kestrel-index/src/lib.rs` `rank`: two stages. Every hit gets a cheap name
  score (`name_score`: whole name / stem 120, whole first word 90, prefix 70, whole inner word 60, word start incl.
  camelCase and letter↔digit 45, anywhere 15; −len/4; typed type +300); the best `max(4×top, 2000)` then get
  `place_score` from the path (noise folders −100, hidden −40, system −25, your own top-level folders +30, depth −2
  per level, modified this week +12). The GUI uses it unless a column header is clicked; `ks -s best`.
- **Learned picks**: `Request.prefer` = (path, bonus) pairs from `~/.config/kestrel/picks.json` (`picks.rs`); the
  daemon resolves each with `lookup` and adds the bonus. Same query ×10, prefix-related query ×6; fades over 30 days.
- **Narrowing**: `kestrel-indexd` keeps each uid's last plain-word result (`LAST`, ≤2M hits, same gids and epoch) and
  searches only those hits plus entries added since when the new query extends it (`query::narrows`). Skipped
  when the old result is over a quarter of the index (scanning in order is faster). Tests check it matches a fresh search.
- **Quick search** (`quick.rs`, `launcher.rs`, `calc.rs`): `kestrel --quick` is its own unique GApplication
  (`dev.kestrel.Kestrel.Quick`) that holds itself after the first use. The shortcut is a GNOME custom keybinding
  written by Preferences (`quick::set_shortcut`, path `.../custom-keybindings/kestrel-quick/`). Headless check:
  `GDK_BACKEND=broadway kestrel --quick --type TEXT --screenshot OUT.png`.
- Benchmark: `cargo run --release --example rank -- / -- a re report readme` (name sort vs Best Match vs narrowed).
- Not ported: window switcher (`>`, needs a GNOME Shell extension on Wayland), the glass shader, tray icon, self-updating.

## Look: Hallmark restyle, theme Vantage (2026-11-03)
- All styling lives in `crates/kestrel/src/style.css` (light tokens, libadwaita variables mapped to them, rules)
  and `style-dark.css` (dark tokens). `main::install_styles` loads both, adding the dark one only while
  `AdwStyleManager` is dark: a per-stylesheet `prefers-color-scheme` needs GTK 4.20, older than Debian 13/Fedora 41 have.
- Vantage: blue-black ground and steel ink in dark, a derived cool-white light mode; one lime signal for selection,
  focus, the primary action, switches and drive usage. Geologica (OFL) ships in the packages at
  `/usr/share/fonts/{truetype/,}kestrel/`; without it the app falls back to Adwaita Sans.
- GTK CSS gotcha: `:not()` takes one simple selector; a compound one drops the whole rule with a parser warning.
- Before/after screenshots: `.hallmark/compare.html` (not committed). Dev runs see the font with
  `FONTCONFIG_FILE` pointing at a conf that adds `packaging/fonts`.

## Disks fanotify can't mark directly (0.9.42, `kestrel-indexd/src/fan.rs`)
- `fanotify_mark(FAN_MARK_FILESYSTEM)` with file-handle events wants a path whose fsid is the filesystem root's.
  A **btrfs subvolume** has its own fsid: EXDEV. **FUSE** (ntfs-3g) has fsid 0: ENODEV. Until 0.9.41 either one made
  the daemon exit at start.
- btrfs: `top_level` mounts `subvolid=5` over /proc inside a mount namespace that only a throwaway thread lives
  in (`unshare(CLONE_NEWNS)`, `/` made private), opens it and lets the thread end; the mark goes on that fd. The
  mark belongs to the superblock, so it outlives the mount. Mounted read-only or writable to match the filesystem:
  the kernel refuses a mismatch (EBUSY), and refuses the same filesystem twice on one mount point (so not over the
  subvolume's own mount point).
- Every subvolume's events then carry the top level's fsid. A handle opens through any mount of the filesystem, but
  through the wrong one its /proc/self/fd path reads from the top level (`/home/alex`, or `/@home/alex`), so
  `try_mount` accepts a path only if it stats to the same inode as the handle's fd. Events in a subvolume nothing
  mounts resolve nowhere and are skipped.
- Anything else that can't be marked goes on `Fan::unwatched`; `relist_unwatched` re-lists each such mount every
  10 min (KESTREL_UNWATCHED_SECS) and swaps it in whole, like a network share.
- Check: `scripts/smoke-fs.sh` (privileged container, loop images, the unit's capability set).

## Frosted glass (0.9.42, `glass.rs`, `style-glass.css`)
- Protocol: ext-background-effect-v1 (wayland-protocols staging). Kestrel binds the manager and its own
  wl_compositor on GDK's connection (gdk4-wayland `wayland_crate`), on an event queue of its own, and sets a blur
  region on each main window's surface: the window's rectangle inside the surface (`surface_transform` = the
  shadow's width), corners cut row by row (15 px; square when maximised, fullscreen or tiled). Re-sent on every
  surface layout. One effect object per surface, ever: asking twice is a protocol error.
- The look is CSS under `window.glass`: window 58 % of paper-2, header / command bar / sidebar / preview pane
  transparent on it, the file list a further 62 % of paper, hairlines as ink at 12–20 %. Popovers and dialogs solid.
  The class is only set where the compositor reports the blur capability.
- **cosmic-comp quirk** (0.1, Dec 2026): it places the region from the window-geometry corner, not the surface
  corner, so on COSMIC the offset is left out (`glass::cosmic`, by XDG_CURRENT_DESKTOP). If COSMIC fixes that, the
  blur will sit 20 px up and left: drop the special case then. Not checked on KDE.
- Checking it: `XDG_CONFIG_HOME=<dir with kestrel/settings.json {"glass":true}> kestrel DIR`, then
  `cosmic-screenshot --interactive=false -s DIR`; `WAYLAND_DEBUG=1` shows `set_blur_region`.
