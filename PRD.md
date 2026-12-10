# Kestrel — Product Requirements Document

| | |
|---|---|
| Owner | Alex Stoll |
| Status | Draft v2 — 2026-12-09. Sections 3, 5, 9, 10 and 12 rewritten around a definition of 1.0; the version-by-version history moved to `CHANGELOG.md`. The 1.0 definition (section 9) is a proposal for Alex to confirm. |
| Current version | 0.9.43 |
| Platform | Linux on Wayland. Tested in CI on Ubuntu 26.04 (GNOME); developed on Pop!_OS 26.04 (COSMIC). Packages for Debian 13+, Fedora 41+, openSUSE Tumbleweed and Arch (AUR). ext4 and btrfs watched live; NTFS and other FUSE disks re-listed on a timer. |
| Stack | Rust, GTK4 + libadwaita, root index daemon (fanotify), `.deb` + `.rpm` + AUR |
| Companion files | `CHANGELOG.md` (what changed and what was checked, per version), `PLAN.md` (engineering notes), `README.md` (for users) |

![Kestrel social preview](docs/social-preview.png)

*GitHub social preview (1280×640), made by `scripts/social-preview.py` from the icon and `docs/screenshots/kestrel-dark.png` (dark mode, Kestrel Lime); it says only the name, "Find any file the moment you type." and one line about the app (no URL, version or tech stack, so it doesn't go stale); uploaded by hand in Settings → General → Social preview.*

---

## 1. Problem

On Linux, finding a file is slow and lives in a separate place from managing files. Nautilus search is slow and only covers part of the disk. `locate` is hours out of date. FSearch is fast but is a separate app with no file management. On Windows, **Everything** made search instant and global, and **Files** made file management modern. There is no Linux app that does both.

## 2. Vision

**Search is the centre of the app, not a feature hidden inside it.**

You open Kestrel, and the cursor is already in one large search box in the middle of the top bar. Typing anything shows matching files from the whole disk within one keystroke. Browsing folders, previewing, tagging and moving files all happen around that search box. Search should never feel like a mode you switch into.

## 3. Where it stands (0.9.42)

The milestones this document first set (M0 Verify, M1 Search-first shell, M2 Search polish, M3 File manager
parity, M4 Hardening) were all reached by v0.5.0; `CHANGELOG.md` has each one's evidence. Since then the work
has been breadth: archives and previews, the command bar, installers for .deb/.rpm/AppImage, NAS indexing,
packages for other distributions, a look of its own, frosted glass, and grouping, selection and drag-and-drop
(0.9.42).

What is not known yet, and stands between here and 1.0 (section 9):

- Whether the index service runs as installed on a real Fedora btrfs machine with SELinux on (issue #6 was
  fixed and tested in a container only).
- Why one KDE Plasma user's window snaps back after a resize (issue #8, not reproduced).
- Every pointer drag added in 0.9.42 (spring-loaded folders, the drag badge, Columns view, bookmark
  reordering): built, never dragged by hand.
- Frosted glass in light mode and on KDE.
- The section 8 numbers on the current build: the changelog's last measurements are from the early versions.

The reasons the first build (v0.1) was reshaped into a search-first app are kept at the top of
`CHANGELOG.md`.

## 4. Users

- **Primary: Alex.** A power user who lives in the terminal and in GNOME. Has about 2 million files, plus project folders, NAS mounts and Timeshift snapshots. Wants instant search everywhere and a file manager good enough to replace Nautilus day to day.
- **Secondary:** other users of the same machine. They must only ever see files they could see themselves.

## 5. Goals and non-goals

### Goals
1. **G1, search first:** one prominent search box, centred, focused on launch, always visible.
2. **G2, instant:** results update on every keystroke, in under 50 ms on 2 million files.
3. **G3, always correct:** the index reflects changes on disk within 1 second, and survives reboots and event overflows. Where a disk can't be watched (FUSE), Kestrel says so and re-lists it on a timer.
4. **G4, safe:** results never reveal a filename or file contents the asking user couldn't access.
5. **G5, a real file manager:** good enough to set as the default and not go back to Nautilus. That includes organising (grouping, bookmarks), selecting (patterns, checkboxes) and dragging files anywhere a folder is shown.
6. **G6, installs cleanly:** one package per distribution family (`.deb`, `.rpm`, AUR), with no manual steps after installing it.
7. **G7, at home on the desktop it runs on:** follows the system's light/dark and accent colour, and its blur where the desktop offers one (COSMIC, KDE Plasma).

### Non-goals (1.0)
- Windows or macOS builds. X11 sessions beyond "it runs".
- Indexing SFTP or cloud locations. (SMB and NFS shares in `/etc/fstab` marked `x-kestrel` are indexed since 0.9.37; ones opened through GVfs are browsed, not indexed.)
- Cloud sync, file versioning, or a built-in editor.
- Full-text indexing. `content:` stays a brute-force, opt-in search.
- A Flatpak: the index service has to run as root outside any sandbox.

---

## 6. Experience design

### 6.1 Window layout (the main change)

```
┌──────────────────────────────────────────────────────────────────────────────────────┐
│ ‹  ›  ↑      ┌──────────────────────────────────────────────┐ [Everywhere ▾]   ▦ ≡ ⋮ │  ← header
│              │ 🔍  Search files…   ext:pdf  size:>1mb     ✕ │                        │
│              └──────────────────────────────────────────────┘                        │
│ +▾ 📂▾ ☑ │ ↶ ↷ │ 📌 ✂ ⧉▾ 📋▾ │ ✎ │ 📦 ⤓▾ │ 🗑▾ │ ▦▾   (icons; names in tooltips)      │  ← command bar
├────────────┬─────────────────────────────────────────────────────────────┬────────────┤
│ Places     │ ⌂ › Projects › kestrel                          [tab][tab]+ │  Preview   │  ← location bar
│ Bookmarks  │─────────────────────────────────────────────────────────────│            │     per pane
│ Saved      │  Name              Folder            Size   Modified        │            │
│ searches   │  ...                                                        │            │
│ Tags       │                                                             │            │
│ Devices    │                                                             │            │
│            │  1,204 results · 3.1 GB · 12 ms           [Type▾][Date▾][Size▾] │         │  ← status + filters
└────────────┴─────────────────────────────────────────────────────────────┴────────────┘
```

- **The search box is the header's centre widget.** It's always visible: 480 px minimum, 720 px maximum, centred, and taller and more prominent than a normal entry.
- **The breadcrumb path moves out of the header** into a location bar at the top of each pane. With dual pane on, each pane has its own path. There's still only one search box, and it acts on the active pane.
- **A scope selector** sits next to the search box: *Everywhere* / *This folder* / *This folder only (no subfolders)*. It shows plainly what's being searched. *This folder* uses `under:` and *This folder only* uses `parent:`, so you never have to type those.
- **Command bar** (0.9.23–0.9.33) under the header, after Windows Explorer's: New ▾, Open ▾ | Undo,
  Redo | Pin, Cut, Copy ▾, Paste ▾ | Rename | Compress, Extract ▾ | Delete ▾ | View ▾ (Alex's order).
  Icons only (0.9.30): each button's name and shortcut is its tooltip and its accessible name. Sizes by
  the bar's own width (0.9.31, `BAR_SIZES`): large (20 px icons) from 1140 sp, normal from 840, compact
  from 630, all one row; below that two compact rows split between Paste and Rename. **Select** (☑, with
  All / None / Invert beside it while on) and **Properties** (ⓘ) sit at the start of each pane's location
  bar, left of the home crumb (0.9.33); Properties acts on the selection, or the folder. Buttons grey out to
  suit the selection; Extract, Restore and Empty Trash show only while they apply.
- **Focus on launch:** the search box has focus when a window opens. Esc clears it, a second Esc returns to the folder, and Down moves into the results.

### 6.2 Search ↔ browse model
- **Search box:** always searches and never navigates.
- **Going to a path:** Ctrl+L, or clicking the location bar, turns the location bar into an editable path field. Paths and URIs go there, not in the search box.
- **Empty search box:** you're browsing the current folder.
- **Non-empty search box:** you see results in the current tab. The tab title becomes the query, and the location bar shows the scope (e.g. "Everywhere", or "in Projects ›").
- **Clearing the search** returns to exactly the folder, scroll position and selection you had before.
- **Opening a folder from the results** clears the search and browses into it. That step goes into back/forward history.
- **Typing anywhere** in the file list (when no text field has focus) goes into the search box, as it does in Everything.

### 6.3 Results view
- **Columns:** Name (with matched text highlighted), Folder, Size, Modified, Type, plus Tags and Git when relevant. Sorting is done by the daemon, so it's instant at any size.
- **Live summary in the status bar:** "N results · total size · query time", or the query error in red with where it went wrong.
- **Filter chips** under the results: Type (Folders, Documents, Pictures, Audio, Video, Archives, Executables), Date modified, Size. A chip just adds or removes query terms, and the box shows the resulting text so it can be edited. Chips and syntax are two views of the same query.
- **Empty and error states:** "No results" offers to widen the scope. If the daemon is down, the search page says so and offers a *Start Search Service* button (via `pkexec systemctl start kestrel-indexd`).
- **Large result sets:** a million hits scroll smoothly through lazy paging, which v0.1 already does.

### 6.4 Search assistance
- **Autocomplete:** typing a modifier name (`ex` → `ext:`, `dm:` → today/yesterday/…) offers completions in a popover under the box.
- **Recent and saved searches:** focusing the empty box shows the last 10 searches and your saved searches. Ctrl+D saves the current search, which then appears in the sidebar.
- **Syntax help:** ☰ → Search Syntax, or the command palette, opens the cheat sheet; `ks --syntax` prints it.
  (A "?" button beside the box was removed in 0.9.27: it duplicated these and the placeholder shows an example.)
- **Debounce:** results update after a 200 ms typing pause (75 ms until 0.9.22; a bare `.` or `*` waits for
  more). Pressing Enter commits the query to history.

### 6.5 File manager (kept from v0.1, polished)
- **Tabs:** drag tabs between panes and windows; session restore.
- **Dual pane** (F3): F7 copies and F8 moves to the other pane.
- **Views:** details, grid with thumbnails, columns.
- **Preview pane** (Space or Alt+P).
- **File operations:** copy, cut, paste interchangeable with Nautilus; Paste as Link; trash; delete; rename;
  undo with a toast, and redo (Ctrl+Shift+Z / Ctrl+Y).
- **New ▾:** Folder, Shortcut to File / Folder | Text, Markdown | Word, Excel, PowerPoint | PDF. Documents are
  real blank files and open at once in the default app for their type.
- **Select mode:** a checkbox on every row/tile; ticking adds to the selection without clearing it.
  Shift+click ticks a range; the Columns view has the boxes too (0.9.42).
- **Selecting by rule** (0.9.42): Select Matching… (Ctrl+S, `*.jpg`), Select All of This Type; the status bar
  counts the selection's files, folders and size.
- **Organising** (0.9.42): View ▸ Group By Type / Date Modified / Size (headings in the details view), Folders
  First on or off, New Folder with Selection, bookmarks reordered by dragging.
- **Drag and drop** (0.9.42): onto folder rows and tiles, trail folders, tabs, sidebar places and the Columns
  view; folders spring open under a held drag; the pointer says move or copy.
- **New:** a conflict dialog (Replace / Keep both / Skip, with "apply to all") instead of always auto-renaming.
- **New:** inline rename (F2 edits in place) instead of a dialog.
- **Context menu:** Open With, terminal here, tags, compress/extract, properties.
- **Git status column and branch;** colour tags (`tag:`); command palette (Ctrl+Shift+P).

---

## 7. Functional requirements

Priority: **P0** = v1 can't ship without it · **P1** = v1 should have it · **P2** = later.

### 7.1 Search UI
| ID | Requirement | Pri | Acceptance |
|---|---|---|---|
| S1 | Search box is the centred header widget, always visible | P0 | Visible in every state, including browse mode, dual pane, narrow windows (≥ 640 px) |
| S2 | Search box has focus when a window opens | P0 | Launching the app and typing `abc` shows results without a click |
| S3 | Search box never navigates; paths go through Ctrl+L / the location bar | P0 | Typing `/etc/hosts` in the search box searches for it |
| S4 | Scope selector: Everywhere / This folder / This folder only | P0 | Switching scope re-runs the query; the scope shows on screen at all times |
| S5 | Results update while typing (75 ms debounce), with no UI stalls | P0 | Typing at 10 chars/sec never freezes the window; search runs off the main thread |
| S6 | Esc clears the search and restores the previous folder and selection | P0 | Round trip is exact |
| S7 | Typing in the file list sends the text to the search box | P1 | |
| S8 | Status bar: count, total size, query time; parse errors inline | P0 | |
| S9 | Filter chips for type/date/size, kept in sync with the query text | P1 | Clicking "Pictures" adds `pic:`; deleting `pic:` un-highlights the chip |
| S10 | Matched-text highlighting in the Name column | P1 | |
| S11 | Autocomplete for modifiers and their values | P1 | |
| S12 | Recent searches when the box is empty and focused; saved searches (Ctrl+D) in the sidebar | P1 | |
| S13 | Syntax cheat sheet popover from a "?" button in the box | P1 | |
| S14 | Results sorted by any column instantly (daemon-side) | P0 | |
| S15 | "Daemon not running" page with a start button | P0 | |

### 7.2 Index & daemon (exists; P0 items need verifying)
| ID | Requirement | Pri | Acceptance |
|---|---|---|---|
| D1 | Indexes all local filesystems at boot; ready within 10 s of a cold boot | P0 | Measure on Alex's laptop with `systemd-analyze`-style timing |
| D2 | Live updates through fanotify; changes searchable within 1 s | P0 | `scripts/smoke-live.sh` passes as root |
| D3 | Recovers from event-queue overflow with a background rescan; searches keep working | P0 | |
| D4 | Exclude list in `/etc/kestrel/excludes`, default `/timeshift`; editable from Preferences | P0 / P1 | |
| D5 | Results filtered per caller (mode bits); `content:` checks read permission before opening | P0 | Existing tests plus a root-run test |
| D6 | ACL-aware permission filter | P1 | |
| D7 | Saves the index to disk for a faster start, if D1 misses its target | P2 | |
| D8 | Optional HTTP search, off by default | P2 | Exists |
| D9 | Index removable drives when they're mounted; drop them when unmounted | P1 | |

### 7.3 Query language (exists)
AND, OR (`|`), NOT (`!`), quotes, wildcards, `regex:`, `case:`, `path:`, `file:`, `folder:`, `ext:`, `size:`, `dm:`, type macros, `tag:`, `parent:`, `under:`, `depth:`, `empty:`, `content:`, `dupe:`, `sizedupe:`, `namesizedupe:`.
- **P1:** `dc:` (date created), `da:` (date accessed), `len:` (name length), Unicode case-folding, `<grouping>`.

### 7.4 File management
| ID | Requirement | Pri |
|---|---|---|
| F1 | Tabs, dual pane, three views, session restore | P0 (exists) |
| F2 | Copy, move, trash, delete, rename, new folder, undo and redo; clipboard compatible with Nautilus | P0 (exists) |
| F3 | Conflict dialog: Replace / Keep both / Skip / Apply to all | P0 |
| F4 | Inline rename in the list | P1 |
| F5 | Drag and drop onto folders in the list and onto sidebar items, not just the empty background | P1 |
| F6 | Preview pane: images, video/audio, text (with syntax highlighting), PDF, folder totals | P1 (mostly exists) |
| F7 | Git column and branch; colour tags; command palette; properties; archives | P1 (exists) |
| F8 | Can be set as the default file manager (`inode/directory`) without breaking "Show in Folder" from other apps (D-Bus `org.freedesktop.FileManager1`) | P1 |
| F9 | Custom tag names, not just the 7 fixed colours | P2 |
| F10 | Command bar like Explorer's Home ribbon: icons with named tooltips that grow or shrink to stay on one row, two rows only when narrow | P1 (done 0.9.31) |
| F11 | Select mode: checkboxes on items; All / None / Invert | P1 (done 0.9.25) |
| F12 | New ▸ documents (txt, md, docx, xlsx, pptx, pdf) and shortcuts, opened in the default app | P1 (done 0.9.28) |
| F13 | Open With with "Always use for this file type", and Set Default App, so default apps can be changed without leaving Kestrel | P1 (done 0.9.29) |
| F14 | Install a .deb by double-click: wizard (info, installed version, Desktop icon switch), apt via pkexec, Open when done; Browse Archive stays on the right-click menu | P1 (done 0.9.34) |
| F15 | Open File Location on search results | P1 (done 0.9.34) |
| F16 | Install apps from a .deb, .rpm or AppImage by double-click: a click-through wizard (what it is → where it goes → installing → done) with the app's own icon throughout, ending in a launcher with the right icon; AppImages without a password | P1 (Unreleased) |
| F17 | Group By (type, date, size) with headings, and Folders First as a choice; remembered | P1 (done 0.9.42) |
| F18 | Select Matching… by pattern, Select All of This Type, a selection summary in the status bar, Shift+click ranges in select mode | P1 (done 0.9.42) |
| F19 | New Folder with Selection; Copy To… / Move To… on the right-click menu | P1 (done 0.9.42) |
| F20 | Drag and drop everywhere a folder shows: trail, tabs, Columns view; spring-loaded folders; a drag badge with the count; move/copy shown at the pointer | P1 (built 0.9.42, needs a manual drag check) |
| F21 | Bookmarks: reorder by dragging, add by dropping a folder on the heading | P1 (built 0.9.42, needs a manual drag check) |
| F22 | Frosted glass where the desktop blurs behind windows (ext-background-effect-v1); follows COSMIC's Frosted Glass setting by default | P2 (done 0.9.43 on COSMIC) |

### 7.5 CLI
- `ks` mirrors Everything's `es.exe`. It exists; P1 is to add `--scope DIR` and `--count`.

---

## 8. Non-functional requirements

| Area | Target |
|---|---|
| Query latency (2M entries, name query) | p95 < 50 ms in the daemon; < 100 ms from keystroke to pixels |
| Live update latency | < 1 s from a file change to it being searchable |
| Daemon memory | < 300 MB for 2M entries |
| GUI cold start | < 400 ms to an interactive search box |
| UI responsiveness | No main-thread operation over 16 ms during typing or scrolling |
| Security | Filenames and contents never leak across users; the daemon runs hardened (current unit); HTTP is off by default |
| Accessibility | Every action reachable by keyboard; screen-reader labels on all icon buttons (command bar: met in 0.9.30, checked by a feature test); works with GNOME large text and high contrast |
| Test reliability | `scripts/feature-test.py` and `scripts/ui-check.sh` pass on every run, under load too. A flaky test is fixed at its cause, never retried until green; a check must be able to fail (it looks at the thing under test, not at something that's always on screen) |
| Theming | Follows system light/dark and accent colour (libadwaita) |

---

## 9. What 1.0 means

*Proposed 2026-12-09 (Claude, from the goals above and the open items in section 3). Alex to confirm or cut.*

1.0 is not more features. It is the point where every claim in this document has been checked on the
machines people actually install it on, and the checks run without anyone remembering to run them.

| # | 1.0 requires | How it's shown | Today |
|---|---|---|---|
| 1 | Every **P0** row in section 7 passes | `scripts/ui-check.sh`, `scripts/feature-test.py`, `scripts/smoke-live.sh` (as root, installed service) | ui-check passes on 0.9.42; feature-test and smoke-live not re-run on 0.9.42 |
| 2 | The index service starts and stays live on each supported layout: ext4, btrfs subvolumes (Fedora, openSUSE), a machine with an NTFS disk | `scripts/smoke-fs.sh` in CI, plus one confirmation from a real Fedora install with SELinux enforcing | Container test passes; real Fedora unconfirmed (#6) |
| 3 | Each package installs with its distribution's own tool and the app starts | CI installs the `.rpm` on Fedora and openSUSE; the `.deb` on Ubuntu; the AUR package builds | CI jobs written, not yet run on GitHub |
| 4 | No open bug where the window misbehaves on a supported desktop (GNOME, COSMIC, KDE Plasma) | Issue tracker | #8 open (KDE resize) |
| 5 | A written drag-and-drop checklist passes by hand on Wayland: every target in F5, F20 and F21 | `docs/` checklist, ticked per release | Checklist not written; 0.9.42 drags untested |
| 6 | Section 8's numbers measured on the release build and recorded | A table in `CHANGELOG.md` for the 1.0 entry | Not measured on a recent build |
| 7 | The permission promise (G4) holds under a multi-user test that runs in CI | Extend the root-run test in `smoke-live.sh` to a second user, run in the privileged job | Exists as a manual root run |
| 8 | Two weeks of Alex using it as the default file manager without going back | Alex | Not started on Pop!_OS |

After 1.0: anything in section 7 marked P2, nested btrfs subvolumes without their own mount.

---

## 10. Success metrics
- Alex uses Kestrel instead of the desktop's own file manager for 2 weeks straight (row 8 above).
- Median time from launch to opening the file you were looking for is under 3 seconds.
- Zero results that should have been hidden, found by an automated multi-user test.
- Every test script passes on every release, and CI runs all of them that can run without Alex's machine.
- A bug reported from another distribution is reproduced in a container before it is fixed (as #6, #7 and #9 were).

---

## 11. Decisions
- 2026-10-25: search box **centred in the header**; default scope **Everywhere**.
- 2026-10-27/28 (Alex): an Explorer-style **command bar**, labelled, in Alex's order (6.1); one row when it
  fits, two otherwise. Properties has an info icon (the old one read as Settings). Move to / Copy to stay in
  the palette only. The search "?" button goes (6.4).
- 2026-10-28 (Alex): command bar **icons only**, names on hover; Properties moves to the location bar,
  left of the home button.
- 2026-10-28: **New ▸ order** (Claude chose it, at Alex's request): organising items first (Folder, Shortcuts), then plain text,
  Office in its own order, PDF last (usually exported, rarely started blank).
- 2026-12-09 (Alex): **Move To… and Copy To… go on the right-click menu** as well as the palette (reverses the
  2026-10-27 line above), with New Folder with Selection beside them.
- 2026-12-09 (Alex): **Frosted glass** follows COSMIC's and KDE's blur, as a switch that is off by default.
- 2026-12-09 (Alex, later the same day): on Pop!_OS Kestrel **follows COSMIC's Frosted Glass setting** by default, like the Terminal; the switch is now Follow System / On / Off.
- 2026-12-09: the Arch package is **kestrel-file-manager-bin** (issue #9: `kestrel-bin` belongs to another project).

## 11a. Status log
Moved to `CHANGELOG.md` on 2026-12-09 (it had grown to two thirds of this file). New entries go there.

## 12. Open questions (for Alex)
Settled since the first draft: search box placement and default scope (Decisions, 2026-10-25); opening a
folder from the results leaves the search (6.2); default file manager stays opt-in, a menu toggle (v0.4.0).

1. **Is section 9 the right bar for 1.0?** In particular rows 5 (a manual drag checklist per release) and 8.
2. **Name:** keep "Kestrel"? The AUR clash (#9) was solved by renaming the package, not the app; `/usr/bin/kestrel` still collides with the other project on Arch.
3. **Other users:** is this machine single-user in practice? The ACL filter (D6) shipped anyway; this now only decides how much multi-user testing row 7 needs.
4. **KDE:** is Plasma a supported desktop (then #8 blocks 1.0) or "it runs"?
