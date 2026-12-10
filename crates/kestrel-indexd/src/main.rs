//! kestrel-indexd: indexes every local filesystem, keeps it live via fanotify, re-lists network
//! shares from /etc/fstab on a timer, answers
//! queries on a Unix socket filtered to what the caller could see themselves.

mod fan;
mod http;
mod share;

use kestrel_index::proto::{Hit, MAX_PREFER, Request, Response, ShareState, ShareStatus, socket_path};
use kestrel_index::scan::{load_excludes, local_mounts, network_mounted, network_shares, reconcile, scan_all};
use kestrel_index::{Cred, Extra, Index, Kind, Query, Sort};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

const EXCLUDES_FILE: &str = "/etc/kestrel/excludes";
/// systemd's StateDirectory=kestrel (0700, root). KESTREL_STATE overrides it for testing.
const STATE_FILE: &str = "/var/lib/kestrel/index.bin";
/// Any local user may connect: bound what one of them can make root hold.
const MAX_PER_USER: usize = 32;
const MAX_CLIENTS: usize = 256;
/// A request is a query and a few flags; nothing legitimate comes close.
pub const MAX_LINE: u64 = 64 * 1024;

/// One line, at most MAX_LINE bytes; Err(InvalidData) if longer (the connection is then dropped).
pub fn read_line_limited(r: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<usize> {
    use std::io::Read;
    buf.clear();
    let n = r.take(MAX_LINE + 1).read_until(b'\n', buf)?;
    if n as u64 > MAX_LINE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "request too long"));
    }
    Ok(n)
}

/// Save at most this often while files keep changing (plus always on shutdown).
const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

fn state_file() -> PathBuf {
    std::env::var_os("KESTREL_STATE").map_or_else(|| PathBuf::from(STATE_FILE), PathBuf::from)
}

fn now_nanos() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
}

/// Write the index to disk (skipped until the first scan or a snapshot load has given us one).
fn save_snapshot(ix: &RwLock<Index>) {
    let t = Instant::now();
    let r = ix.read().unwrap();
    if r.epoch == 0 {
        return;
    }
    let path = state_file();
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match kestrel_index::snapshot::save(&r, &path) {
        Ok(()) => log(format_args!("saved index snapshot ({} entries, {:.1?})", r.len(), t.elapsed())),
        Err(e) => log(format_args!("couldn't save snapshot to {}: {e}", path.display())),
    }
}

/// SIGTERM (systemd stop, shutdown) and SIGINT: save, then exit. Must be called before any other
/// thread starts, so they all inherit the blocked mask and only this thread receives the signal.
/// SIGHUP (`systemctl reload kestrel-indexd`) re-lists network shares now.
fn handle_shutdown(ix: Arc<RwLock<Index>>, reload: std::sync::mpsc::Sender<()>) {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGHUP);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        std::thread::spawn(move || {
            loop {
                let mut sig = 0;
                libc::sigwait(&set, &mut sig);
                if sig == libc::SIGHUP {
                    log("reload: re-listing network shares");
                    let _ = reload.send(());
                    continue;
                }
                log("stopping: saving index");
                save_snapshot(&ix);
                std::process::exit(0);
            }
        });
    }
}

fn log(msg: impl std::fmt::Display) {
    eprintln!("kestrel-indexd: {msg}");
}

fn rescan(excludes: &[PathBuf]) -> Index {
    let t = Instant::now();
    let (mut ix, s) = scan_all(excludes);
    ix.shrink();
    // the scan's temporary maps are freed by now; hand that memory back to the OS (was ~550 MB kept)
    unsafe { libc::malloc_trim(0) };
    log(format_args!(
        "indexed {} entries in {:.1?} ({} errors, ~{} MB)",
        ix.len(),
        t.elapsed(),
        s.errors,
        ix.approx_bytes() >> 20
    ));
    ix
}

/// Swap in a fresh scan of the local disks, carrying the network shares over from the old index:
/// they're re-listed on their own schedule (refresh_shares), not by a local rescan.
fn swap_in(ix: &RwLock<Index>, mut fresh: Index, excludes: &[PathBuf]) {
    let mut w = ix.write().unwrap();
    for s in network_shares(excludes) {
        if let Some(id) = w.root_id(&s) {
            fresh.graft(&w, id);
        }
    }
    *w = fresh;
}

/// Each share's status by mount point, and the running listing's entry count, for the Network page.
static SHARES: std::sync::Mutex<Vec<ShareStatus>> = std::sync::Mutex::new(Vec::new());
static LISTED_SO_FAR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn set_share(path: &std::path::Path, f: impl FnOnce(&mut ShareStatus)) {
    let p = path.to_string_lossy();
    let mut all = SHARES.lock().unwrap();
    let i = match all.iter().position(|s| s.path == p) {
        Some(i) => i,
        None => {
            all.push(ShareStatus { path: p.into_owned(), ..Default::default() });
            all.len() - 1
        }
    };
    f(&mut all[i]);
}

/// Shares in fstab the caller can open, with their status (Waiting until first seen).
fn share_status(ix: &Index, cred: &Cred) -> Vec<ShareStatus> {
    let all = SHARES.lock().unwrap();
    network_shares(&load_excludes(EXCLUDES_FILE.as_ref()))
        .into_iter()
        .filter(|p| ix.root_id(p).is_none_or(|r| ix.can_open(r, cred)))
        .map(|p| {
            let path = p.to_string_lossy().into_owned();
            let mut st = all.iter().find(|s| s.path == path).cloned().unwrap_or(ShareStatus { path, ..Default::default() });
            if st.state == ShareState::Listing {
                st.entries = LISTED_SO_FAR.load(std::sync::atomic::Ordering::Relaxed);
            }
            st
        })
        .collect()
}

/// How often network shares are re-listed (KESTREL_SHARE_SECS overrides, for tests).
fn share_every() -> std::time::Duration {
    let secs = std::env::var("KESTREL_SHARE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(3 * 3600);
    std::time::Duration::from_secs(secs)
}

/// Network shares send no change events: list each one now, then every share_every() or on SIGHUP.
/// A share that isn't mounted or fails partway keeps its last listing (a laptop away from home
/// keeps finding what's on the NAS).
fn refresh_shares(ix: Arc<RwLock<Index>>, excludes: Vec<PathBuf>, changes: Arc<std::sync::atomic::AtomicU64>, wake: std::sync::mpsc::Receiver<()>) {
    loop {
        // a share taken out of fstab (Stop Indexing) leaves the index too
        let keep: Vec<PathBuf> = local_mounts(&excludes).into_iter().chain(network_shares(&excludes)).collect();
        let stale: Vec<PathBuf> =
            ix.read().unwrap().roots().map(|r| PathBuf::from(std::ffi::OsStr::from_bytes(r))).filter(|r| !keep.contains(r)).collect();
        for r in stale {
            if ix.write().unwrap().remove_root(&r) {
                log(format_args!("no longer indexed: {}", r.display()));
            }
        }
        for s in network_shares(&excludes) {
            // reading the folder lets an automount (x-systemd.automount) mount it
            let _ = std::fs::read_dir(&s);
            if !network_mounted(&s) {
                log(format_args!("{}: not mounted, keeping its last listing", s.display()));
                set_share(&s, |st| st.state = ShareState::Offline);
                continue;
            }
            let t = Instant::now();
            let mut fresh = Index::default();
            LISTED_SO_FAR.store(0, std::sync::atomic::Ordering::Relaxed);
            set_share(&s, |st| st.state = ShareState::Listing);
            // ponytail: a few unreadable folders are normal; more means the share dropped mid-scan
            match kestrel_index::scan::scan_share(&mut fresh, &s, &excludes, &LISTED_SO_FAR) {
                Ok(st) if st.errors <= 10 && fresh.root_id(&s).is_some() => {
                    let mut w = ix.write().unwrap();
                    w.remove_root(&s);
                    w.graft(&fresh, fresh.root_id(&s).unwrap());
                    drop(w);
                    changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    log(format_args!("share {}: {} entries in {:.1?} ({} errors)", s.display(), st.entries, t.elapsed(), st.errors));
                    let now = (now_nanos() / 1_000_000_000) as i64;
                    set_share(&s, |x| (x.state, x.entries, x.at, x.errors) = (ShareState::Listed, st.entries, now, st.errors));
                }
                Ok(st) => {
                    log(format_args!("share {}: {} folders unreadable, keeping its last listing", s.display(), st.errors));
                    set_share(&s, |x| (x.state, x.errors) = (ShareState::Failed, st.errors));
                }
                Err(e) => {
                    log(format_args!("share {}: {e}, keeping its last listing", s.display()));
                    set_share(&s, |x| x.state = ShareState::Offline);
                }
            }
        }
        let _ = wake.recv_timeout(share_every());
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    share::command(&args);
    let watch = !args.iter().any(|a| a == "--no-watch");
    let excludes = load_excludes(EXCLUDES_FILE.as_ref());
    log(format_args!("excludes: {excludes:?}"));

    // watch before the first scan so nothing changing during it is missed; events queue in the kernel meanwhile
    let fan = watch.then(|| {
        let mut fan = fan::Fan::new().unwrap_or_else(|e| {
            log(format_args!("can't watch for changes ({}). Run with --no-watch for a static index.", fan::why(&e)));
            std::process::exit(1);
        });
        // one disk that can't be watched doesn't stop the others: it's re-listed on a timer
        for m in local_mounts(&excludes) {
            watch_mount(&mut fan, &m);
        }
        fan
    });
    // answer on the socket right away. Last run's snapshot makes search work immediately; without
    // one, the index has epoch 0 = "indexing" until the first scan lands.
    let ix = Arc::new(RwLock::new(Index::default()));
    let (reload_tx, reload_rx) = std::sync::mpsc::channel();
    handle_shutdown(ix.clone(), reload_tx);
    let t = Instant::now();
    match kestrel_index::snapshot::load(&state_file()) {
        Ok(mut snap) => {
            snap.epoch = now_nanos();
            let age = std::fs::metadata(state_file())
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|m| m.elapsed().ok());
            log(format_args!(
                "loaded snapshot: {} entries in {:.1?} (saved {} min ago); rescanning in the background",
                snap.len(),
                t.elapsed(),
                age.map_or(0, |a| a.as_secs() / 60)
            ));
            *ix.write().unwrap() = snap;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log(format_args!("ignoring snapshot: {e}")),
    }
    let changes = Arc::new(std::sync::atomic::AtomicU64::new(0));

    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if let Some(addr) = flag("--http") {
        let Some(user) = flag("--http-user") else {
            log("--http needs --http-user NAME: results are filtered to what that user may see");
            std::process::exit(1);
        };
        if let Err(e) = http::serve(&addr, &user, ix.clone()) {
            log(e);
            std::process::exit(1);
        }
        log(format_args!("http search on http://{addr}/ as {user}"));
    }

    let (ix2, excludes2, changes2) = (ix.clone(), excludes.clone(), changes.clone());
    std::thread::spawn(move || {
        let fresh = rescan(&excludes2);
        swap_in(&ix2, fresh, &excludes2);
        changes2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(fan) = fan {
            watch_loop(fan, ix2, excludes2, changes2);
        }
    });
    let (ix4, excludes4, changes4) = (ix.clone(), excludes.clone(), changes.clone());
    std::thread::spawn(move || refresh_shares(ix4, excludes4, changes4, reload_rx));
    // periodic save, so a crash or power cut loses at most SAVE_EVERY of changes
    let (ix3, changes3) = (ix.clone(), changes.clone());
    std::thread::spawn(move || {
        let mut saved = 0;
        loop {
            std::thread::sleep(SAVE_EVERY);
            let now = changes3.load(std::sync::atomic::Ordering::Relaxed);
            if now != saved {
                save_snapshot(&ix3);
                saved = now;
            }
        }
    });
    serve(ix);
}

/// How often a mount without live events is re-listed (KESTREL_UNWATCHED_SECS overrides, for tests).
fn unwatched_every() -> std::time::Duration {
    let secs = std::env::var("KESTREL_UNWATCHED_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(600);
    std::time::Duration::from_secs(secs)
}

/// Watch a mount for live changes, or say why not and what happens instead.
fn watch_mount(fan: &mut fan::Fan, m: &std::path::Path) {
    if let Err(e) = fan.add(m) {
        log(format_args!(
            "{}: can't be watched for live changes ({}); listing it again every {} min instead",
            m.display(),
            fan::why(&e),
            unwatched_every().as_secs().div_ceil(60)
        ));
    }
}

/// List the mounts that send no events again, each swapped in whole like a network share.
/// Queries keep using the old listing while a new one is read.
fn relist_unwatched(fan: &fan::Fan, ix: &RwLock<Index>, excludes: &[PathBuf]) {
    for m in fan.unwatched() {
        let mut fresh = Index::default();
        // a failed listing (the drive just went) keeps the old one; sync_mounts drops it if it's gone
        if kestrel_index::scan::scan(&mut fresh, m, excludes).is_err() {
            continue;
        }
        let Some(root) = fresh.root_id(m) else { continue };
        let mut w = ix.write().unwrap();
        if w.remove_root(m) {
            w.graft(&fresh, root);
        }
    }
}

/// Index drives that appeared, drop ones that went away (USB sticks, SD cards, external disks).
// ponytail: scans a new drive under the write lock; queries wait for it (~1 s per 100k files).
fn sync_mounts(fan: &mut fan::Fan, ix: &RwLock<Index>, excludes: &[PathBuf]) {
    let now = local_mounts(excludes);
    let shares = network_shares(excludes);
    let have: Vec<PathBuf> = ix.read().unwrap().roots().map(|r| PathBuf::from(std::ffi::OsStr::from_bytes(r))).collect();
    for gone in have.iter().filter(|h| !now.contains(h) && !shares.contains(h)) {
        fan.forget(gone);
        if ix.write().unwrap().remove_root(gone) {
            log(format_args!("unmounted: {}", gone.display()));
        }
    }
    for new in now.iter().filter(|n| !have.contains(n)) {
        watch_mount(fan, new);
        let t = Instant::now();
        let mut w = ix.write().unwrap();
        match kestrel_index::scan::scan(&mut w, new, excludes) {
            Ok(s) => log(format_args!("mounted: {} ({} entries in {:.1?})", new.display(), s.entries, t.elapsed())),
            Err(e) => log(format_args!("can't scan {}: {e}", new.display())),
        }
    }
}

/// After a lost event, rescan, but not more often than this (KESTREL_LOST_GAP_SECS overrides, for
/// tests): a build that churns thousands of temp folders can lose many events in a row, and a rescan
/// costs ~20 s of CPU.
fn lost_rescan_gap() -> std::time::Duration {
    let secs = std::env::var("KESTREL_LOST_GAP_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(600);
    std::time::Duration::from_secs(secs)
}

/// Swap in a full rescan, then reconcile drives: the scan only saw what was mounted when it began,
/// so a drive unplugged meanwhile would come back and one plugged in meanwhile would vanish.
fn install(fresh: Index, fan: &mut fan::Fan, ix: &RwLock<Index>, excludes: &[PathBuf]) {
    swap_in(ix, fresh, excludes);
    sync_mounts(fan, ix, excludes);
}

fn watch_loop(mut fan: fan::Fan, ix: Arc<RwLock<Index>>, excludes: Vec<PathBuf>, changes: Arc<std::sync::atomic::AtomicU64>) {
    // the first scan ran before this loop: catch drives that came or went during it
    sync_mounts(&mut fan, &ix, &excludes);
    // /proc/self/mounts signals POLLPRI whenever something is mounted or unmounted
    let mounts = std::fs::File::open("/proc/self/mounts").ok();
    let mut last_rescan = Instant::now();
    let mut repair_pending = false;
    let gap = lost_rescan_gap();
    let (mut last_relist, relist_every) = (Instant::now(), unwatched_every());
    loop {
        if !fan.unwatched().is_empty() && last_relist.elapsed() >= relist_every {
            relist_unwatched(&fan, &ix, &excludes);
            changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            last_relist = Instant::now();
        }
        // a pending repair rescan runs once the gap since the last rescan has passed
        if repair_pending && last_rescan.elapsed() >= gap {
            log("rescanning to pick up changes whose events were lost");
            let fresh = rescan(&excludes);
            install(fresh, &mut fan, &ix, &excludes);
            changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (last_rescan, repair_pending) = (Instant::now(), false);
            last_relist = Instant::now();
        }
        // wake for whichever timer is due first; with neither running, only for events
        let repair_in = repair_pending.then(|| gap.saturating_sub(last_rescan.elapsed()));
        let relist_in = (!fan.unwatched().is_empty()).then(|| relist_every.saturating_sub(last_relist.elapsed()));
        let timeout = match repair_in.into_iter().chain(relist_in).min() {
            Some(d) => d.as_millis().clamp(1, i32::MAX as u128) as i32,
            None => -1,
        };
        let mut fds = vec![libc::pollfd {
            fd: fan.raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        if let Some(m) = &mounts {
            fds.push(libc::pollfd {
                fd: m.as_raw_fd(),
                events: libc::POLLPRI,
                revents: 0,
            });
        }
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } < 0 {
            continue; // EINTR
        }
        if fds.get(1).is_some_and(|f| f.revents & (libc::POLLPRI | libc::POLLERR) != 0) {
            sync_mounts(&mut fan, &ix, &excludes);
            changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if fds[0].revents & libc::POLLIN == 0 {
            continue;
        }
        let events = match fan.read() {
            Ok(e) => e,
            Err(e) => {
                log(format_args!("fanotify read: {e}"));
                std::process::exit(1);
            }
        };
        let mut overflow = false;
        // coalesce: last state on disk wins, `fresh` sticks if any event said so
        let mut paths: HashMap<PathBuf, bool> = HashMap::new();
        for e in events {
            match e {
                fan::Event::Overflow => overflow = true,
                fan::Event::Lost => repair_pending = true,
                fan::Event::Path(p, fresh) => *paths.entry(p).or_default() |= fresh,
            }
        }
        changes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let compact = {
            let mut w = ix.write().unwrap();
            for (p, fresh) in &paths {
                reconcile(&mut w, p, *fresh, &excludes);
            }
            w.gone > w.len() / 4
        };
        if overflow || compact {
            log(if overflow { "event queue overflow, rescanning" } else { "compacting" });
            // queries keep using the old index while this runs; events queue in the kernel and replay after
            let fresh = rescan(&excludes);
            install(fresh, &mut fan, &ix, &excludes);
            // a full rescan also covers anything lost so far, and the mounts without events
            (last_rescan, repair_pending) = (Instant::now(), false);
            last_relist = Instant::now();
        }
    }
}

fn serve(ix: Arc<RwLock<Index>>) {
    let sock = PathBuf::from(socket_path());
    if let Some(dir) = sock.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).unwrap_or_else(|e| {
        log(format_args!("bind {}: {e}", sock.display()));
        std::process::exit(1);
    });
    // anyone may connect; results are filtered by the caller's credentials
    let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o666));
    log(format_args!("listening on {}", sock.display()));
    // open connections per uid; one user can't take every slot from the others
    let open: Arc<std::sync::Mutex<HashMap<u32, usize>>> = Arc::default();
    for conn in listener.incoming().flatten() {
        let Some(cred) = peer_cred(&conn) else { continue };
        let uid = cred.uid;
        {
            let mut o = open.lock().unwrap();
            let total: usize = o.values().sum();
            let mine = o.entry(uid).or_default();
            if *mine >= MAX_PER_USER || total >= MAX_CLIENTS {
                continue; // dropping `conn` closes it; the client sees EOF and can retry
            }
            *mine += 1;
        }
        let (ix, open) = (ix.clone(), open.clone());
        std::thread::spawn(move || {
            let _ = handle(conn, &ix, &cred);
            let mut o = open.lock().unwrap();
            if let Some(n) = o.get_mut(&uid) {
                *n -= 1;
                if *n == 0 {
                    o.remove(&uid);
                }
            }
        });
    }
}

/// uid and gid from SO_PEERCRED, supplementary groups from SO_PEERGROUPS: both are the
/// credentials the peer had when it connected, captured by the kernel (looking them up by pid
/// in /proc raced with that pid exiting and being reused).
fn peer_cred(s: &UnixStream) -> Option<Cred> {
    let mut uc: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut uc as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if r != 0 {
        return None;
    }
    // primary gid first: read_as_caller uses it as the fsgid
    let mut gids = vec![uc.gid];
    gids.extend(peer_groups(s)?);
    Some(Cred { uid: uc.uid, gids })
}

/// SO_PEERGROUPS (Linux 4.13+): the peer's supplementary groups. ERANGE means the buffer was too
/// small, with the needed size in `len`.
fn peer_groups(s: &UnixStream) -> Option<Vec<u32>> {
    const SO_PEERGROUPS: libc::c_int = 59;
    let mut groups = vec![0u32; 64];
    loop {
        let mut len = (groups.len() * size_of::<u32>()) as libc::socklen_t;
        let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, SO_PEERGROUPS, groups.as_mut_ptr().cast(), &mut len) };
        if r == 0 {
            groups.truncate(len as usize / size_of::<u32>());
            return Some(groups);
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ERANGE) || len as usize <= groups.len() * size_of::<u32>() {
            return None;
        }
        groups.resize(len as usize / size_of::<u32>(), 0);
    }
}

/// (query, sort, descending, index epoch): a later page may reuse the hits only if all match.
type PageKey = (String, Sort, bool, u64);

fn handle(conn: UnixStream, ix: &RwLock<Index>, cred: &Cred) -> std::io::Result<()> {
    let mut out = conn.try_clone()?;
    let fd = conn.as_raw_fd();
    // last result on this connection, for paging: (query, sort, desc, epoch) -> (hits, how many are sorted)
    let mut cache: Option<(PageKey, Vec<u32>, usize)> = None;
    let (mut r, mut line) = (BufReader::new(conn), Vec::new());
    while read_line_limited(&mut r, &mut line)? > 0 {
        let resp = match serde_json::from_slice::<Request>(&line) {
            Err(e) => Response {
                error: Some(format!("bad request: {e}")),
                ..Default::default()
            },
            Ok(req) if req.shares => Response {
                shares: share_status(&ix.read().unwrap(), cred),
                ..Default::default()
            },
            Ok(req) => match Query::parse(&req.q) {
                Err(e) => Response {
                    error: Some(e),
                    ..Default::default()
                },
                Ok(_) if ix.read().unwrap().epoch == 0 => Response {
                    indexing: true,
                    error: Some("Still indexing — search will be ready in a moment".into()),
                    ..Default::default()
                },
                Ok(q) => {
                    let ix = ix.read().unwrap();
                    let key = (req.q.clone(), req.sort, req.desc, ix.epoch);
                    let want = req.limit.map(|l| req.offset.saturating_add(l));
                    if !(req.more && cache.as_ref().is_some_and(|(k, ..)| *k == key)) {
                        let extra = Extra {
                            within: narrow_from(cred, &req.q, &ix),
                            prefer: req
                                .prefer
                                .iter()
                                .take(MAX_PREFER)
                                .filter_map(|(p, bonus)| Some((ix.lookup(Path::new(p))?, (*bonus).clamp(0, 1000))))
                                .collect(),
                        };
                        let (hits, sorted) = search_unless_hung_up(&ix, &q, &req, cred, want, fd, &extra).unwrap_or_default();
                        cache = Some((key, hits, sorted));
                    }
                    let (_, hits, sorted) = cache.as_mut().unwrap();
                    // scrolled past the sorted head: finish the sort once
                    if want.is_none_or(|w| w > *sorted) && *sorted < hits.len() {
                        ix.sort_rest(&mut hits[*sorted..], &q, req.sort, req.desc);
                        *sorted = hits.len();
                    }
                    let hits = &*hits;
                    let page = hits.iter().skip(req.offset).take(req.limit.unwrap_or(usize::MAX));
                    let hits_out = page
                        .filter(|&&i| ix.entries[i as usize].kind != Kind::Gone)
                        .map(|&i| {
                            let e = &ix.entries[i as usize];
                            Hit {
                                path: String::from_utf8_lossy(&ix.path(i)).into_owned(),
                                size: e.size,
                                mtime: e.mtime,
                                dir: e.kind == Kind::Dir,
                            }
                        })
                        .collect();
                    // only the first request of a query shows the total size; page fetches skip the pass
                    let bytes = if req.more { 0 } else { hits
                        .iter()
                        .map(|&i| &ix.entries[i as usize])
                        .filter(|e| e.kind == Kind::File)
                        .map(|e| e.size)
                        .sum() };
                    Response {
                        total: hits.len(),
                        bytes,
                        hits: hits_out,
                        error: None,
                        ..Default::default()
                    }
                }
            },
        };
        // one write for the whole reply: serde_json writes token by token, and straight onto the
        // socket that was a system call per token (a 690,000-hit reply took 10 s, now under 1 s)
        let mut reply = serde_json::to_vec(&resp)?;
        reply.push(b'\n');
        out.write_all(&reply)?;
    }
    Ok(())
}

/// Search, giving up if the client hangs up meanwhile (it started a newer query).
/// Each user's last finished search (query, index epoch, hits), so the next keystroke can filter
/// those hits instead of searching the whole index again (`repo` → `repor`). The app opens a new
/// connection per query, so this lives across connections; it is keyed by uid and holds only hits
/// that user was already allowed to see, and is used only while the user's groups are unchanged.
struct LastHits {
    gids: Vec<u32>,
    q: String,
    epoch: u64,
    hits: Vec<u32>,
    /// Index length then: entries added since (new files) are candidates too.
    len: u32,
}

/// Bigger results aren't kept (see `narrow_from`).
const NARROW_MAX: usize = 2_000_000;

static LAST: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<u32, LastHits>>> = std::sync::LazyLock::new(Default::default);

fn narrow_from(cred: &Cred, q: &str, ix: &Index) -> Option<Vec<u32>> {
    let last = LAST.lock().unwrap();
    let l = last.get(&cred.uid)?;
    // filtering a quarter of the index or more is slower than scanning it in order
    if l.gids != cred.gids || l.epoch != ix.epoch || l.hits.len() > ix.len() / 4 || !kestrel_index::query::narrows(&l.q, q) {
        return None;
    }
    let mut v = l.hits.clone();
    v.extend(l.len..ix.len() as u32);
    Some(v)
}

fn remember_hits(cred: &Cred, q: &str, ix: &Index, hits: &[u32]) {
    if !kestrel_index::query::plain(q) {
        return; // folder sizes, scoped and syntax queries never narrow: keep the typing context
    }
    let mut last = LAST.lock().unwrap();
    if hits.len() > NARROW_MAX {
        last.remove(&cred.uid);
        return;
    }
    let hits = hits.to_vec();
    last.insert(
        cred.uid,
        LastHits {
            gids: cred.gids.clone(),
            q: q.to_string(),
            epoch: ix.epoch,
            hits,
            len: ix.len() as u32,
        },
    );
}

/// Search, giving up if the client hangs up meanwhile (it started a newer query): then None.
fn search_unless_hung_up(
    ix: &Index,
    q: &Query,
    req: &Request,
    cred: &Cred,
    top: Option<usize>,
    fd: std::os::fd::RawFd,
    extra: &Extra,
) -> Option<(Vec<u32>, usize)> {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let (cancel, done) = (AtomicBool::new(false), AtomicBool::new(false));
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut p = libc::pollfd { fd, events: libc::POLLRDHUP, revents: 0 };
            while !done.load(Relaxed) {
                // ponytail: 5 ms tick, the most a finished search waits to join; an eventfd if that ever shows
                // SAFETY: one valid pollfd; the fd outlives this scope
                if unsafe { libc::poll(&mut p, 1, 5) } > 0 && p.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR) != 0 {
                    cancel.store(true, Relaxed);
                    return;
                }
            }
        });
        let r = ix.search_with(q, req.sort, req.desc, Some(cred), top, &cancel, extra);
        done.store(true, Relaxed);
        if cancel.load(Relaxed) {
            return None;
        }
        remember_hits(cred, &req.q, ix, &r.0);
        Some(r)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_lines_are_bounded() {
        let mut buf = Vec::new();
        let mut ok = std::io::Cursor::new(b"{\"q\":\"x\"}\nnext\n".to_vec());
        assert_eq!(read_line_limited(&mut ok, &mut buf).unwrap(), 10);
        assert_eq!(read_line_limited(&mut ok, &mut buf).unwrap(), 5);
        assert_eq!(read_line_limited(&mut ok, &mut buf).unwrap(), 0);
        let mut huge = std::io::Cursor::new(vec![b'a'; MAX_LINE as usize + 10]);
        assert_eq!(read_line_limited(&mut huge, &mut buf).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert!(buf.len() as u64 <= MAX_LINE + 1, "never buffers past the limit");
    }

    #[test]
    fn peer_credentials_come_from_the_kernel() {
        let (a, _b) = UnixStream::pair().unwrap();
        let c = peer_cred(&a).unwrap();
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        assert_eq!((c.uid, c.gids[0]), (uid, gid), "uid and primary gid first");
        let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        let mut mine = vec![0; n as usize];
        unsafe { libc::getgroups(n, mine.as_mut_ptr()) };
        let mut got = c.gids[1..].to_vec();
        got.sort();
        mine.sort();
        assert_eq!(got, mine, "supplementary groups via SO_PEERGROUPS");
    }
}
