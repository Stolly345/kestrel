//! fanotify filesystem-wide watch, reporting (directory handle, name) per event.
//! Needs CAP_SYS_ADMIN (filesystem marks) and CAP_DAC_READ_SEARCH (open_by_handle_at).
//!
//! Not every filesystem can be watched this way, and one that can't must not stop the rest:
//! - a btrfs subvolume refuses the mark with EXDEV (the kernel wants the filesystem's own root),
//!   so it is marked through its top level instead (`top_level`);
//! - FUSE (ntfs-3g and friends) has no filesystem id and refuses with ENODEV; such a mount goes on
//!   the `unwatched` list and the daemon re-lists it on a timer.

use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use kestrel_index::scan::unescape;
use std::path::{Path, PathBuf};

const FAN_CLOEXEC: u32 = 0x1;
const FAN_UNLIMITED_QUEUE: u32 = 0x10;
const FAN_REPORT_DFID_NAME: u32 = 0x400 | 0x800;
const FAN_MARK_ADD: u32 = 0x1;
const FAN_MARK_FILESYSTEM: u32 = 0x100;

const FAN_ATTRIB: u64 = 0x4;
const FAN_CLOSE_WRITE: u64 = 0x8;
const FAN_MOVED_FROM: u64 = 0x40;
const FAN_MOVED_TO: u64 = 0x80;
const FAN_CREATE: u64 = 0x100;
const FAN_DELETE: u64 = 0x200;
const FAN_Q_OVERFLOW: u64 = 0x4000;
const FAN_ONDIR: u64 = 0x4000_0000;

const WATCH: u64 = FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_ATTRIB | FAN_CLOSE_WRITE | FAN_ONDIR;
const FAN_EVENT_INFO_TYPE_DFID_NAME: u8 = 2;

/// Log each kind of event-resolution failure once, instead of silently dropping every event.
fn warn_once(what: &str, e: &io::Error) {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(String, i32)>> = Mutex::new(Vec::new());
    let key = (what.to_string(), e.raw_os_error().unwrap_or(0));
    let mut seen = SEEN.lock().unwrap();
    if !seen.contains(&key) {
        eprintln!("kestrel-indexd: {what} failed: {e} (a rescan will pick up what was missed)");
        seen.push(key);
    }
}

pub enum Event {
    /// Kernel queue overflowed: the index can no longer be trusted, rescan.
    Overflow,
    /// `fresh` = created or moved in.
    Path(PathBuf, bool),
    /// An event we couldn't turn into a path (not the harmless "already deleted" kind): the index
    /// may now miss a change, so the daemon schedules a rescan.
    Lost,
}

fn test_lose() -> Option<&'static str> {
    static T: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    T.get_or_init(|| std::env::var("KESTREL_TEST_LOSE").ok().filter(|s| !s.is_empty())).as_deref()
}

/// What became of one event's handle.
enum Resolved {
    Path(PathBuf),
    /// Nothing to do: the folder is already gone (its parent's event covers it), or it's on a
    /// filesystem we no longer watch.
    Skip,
    Lost,
}

/// One watched mount point. Opened only while resolving a handle: holding an fd on a mount
/// would make unmounting a USB drive fail with "target is busy".
struct Watched {
    /// The filesystem id its events carry.
    fsid: [i32; 2],
    path: PathBuf,
    /// Marked through the filesystem's top level (a btrfs subvolume). Every subvolume's events
    /// then carry the same fsid, whichever mount the change happened under, so a resolved path
    /// only counts once it's checked to name the folder the event is about.
    shared: bool,
}

pub struct Fan {
    fd: OwnedFd,
    mounts: Vec<Watched>,
    /// Mounts that couldn't be marked: no live events, the daemon re-lists them on a timer.
    unwatched: Vec<PathBuf>,
}

/// What one mount made of an event's folder handle.
enum Tried {
    Dir(PathBuf),
    /// The folder is already deleted.
    Gone,
    /// It resolved, but not to a path under this mount (another subvolume's folder).
    NotHere,
    Lost,
}

fn check(r: i32) -> io::Result<i32> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn cpath(p: &Path) -> CString {
    CString::new(p.as_os_str().as_bytes()).unwrap()
}

fn fsid(p: &Path) -> io::Result<[i32; 2]> {
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    check(unsafe { libc::statfs(cpath(p).as_ptr(), &mut st) })?;
    // fsid_t's field is private in libc; it is two c_ints.
    Ok(unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(st.f_fsid) })
}

fn fsid_of(fd: &OwnedFd) -> io::Result<[i32; 2]> {
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    check(unsafe { libc::fstatfs(fd.as_raw_fd(), &mut st) })?;
    Ok(unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(st.f_fsid) })
}

/// The root of the btrfs filesystem that the subvolume mounted at `m` belongs to.
///
/// The top level (subvolid=5) is rarely mounted anywhere (Fedora and openSUSE mount only
/// subvolumes), so it is mounted here: over /proc, in a mount namespace that only a
/// throwaway thread ever lives in. Nothing else sees that mount, and it goes away with the fd.
fn top_level(m: &Path) -> io::Result<OwnedFd> {
    use std::ptr::null;
    // mountinfo: "id parent maj:min root MOUNTPOINT opts … - FSTYPE SOURCE SUPER-OPTS"
    let text = std::fs::read_to_string("/proc/self/mountinfo")?;
    let (dev, read_only) = text
        .lines()
        .rev()
        .filter_map(|l| l.split_once(" - "))
        .map(|(mount, fs)| (mount.split(' ').collect::<Vec<_>>(), fs.split(' ').collect::<Vec<_>>()))
        .find(|(mount, fs)| mount.len() >= 5 && fs.len() >= 3 && fs[0] == "btrfs" && Path::new(&unescape(mount[4])) == m)
        .map(|(_, fs)| (unescape(fs[1]), fs[2].split(',').any(|o| o == "ro")))
        .ok_or_else(|| io::Error::other("not a btrfs mount"))?;
    // mount it the way the filesystem already is: asking for read-only on a writable one is
    // refused (EBUSY), and asking for writable on a read-only one would make it writable
    let flags = if read_only { libc::MS_RDONLY } else { 0 };
    // where to mount it: any folder that isn't itself this filesystem's mount point (the kernel
    // refuses a filesystem twice on one spot), and /proc can't be: it was just read as procfs
    let (dev, at) = (CString::new(dev)?, c"/proc");
    std::thread::spawn(move || {
        check(unsafe { libc::unshare(libc::CLONE_NEWNS) })?;
        // nothing mounted in here may spread back to the real mount table
        check(unsafe { libc::mount(null(), c"/".as_ptr(), null(), libc::MS_REC | libc::MS_PRIVATE, null()) })?;
        check(unsafe { libc::mount(dev.as_ptr(), at.as_ptr(), c"btrfs".as_ptr(), flags, c"subvolid=5".as_ptr().cast()) })?;
        let fd = check(unsafe { libc::open(at.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) })?;
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    })
    .join()
    .unwrap_or_else(|_| Err(io::Error::other("the mount thread died")))
}

/// Why a mount can't be watched, for the log: the kernel's error alone ("No such device") reads
/// like a missing disk.
pub fn why(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ENODEV) => format!("{e}: this kind of filesystem, FUSE for one (ntfs-3g), reports no changes"),
        Some(libc::EOPNOTSUPP) => format!("{e}: this kind of filesystem reports no changes"),
        Some(libc::EPERM) | Some(libc::EACCES) => format!("{e}: kestrel-indexd needs to run as root"),
        _ => e.to_string(),
    }
}

impl Fan {
    /// The event queue alone; `add` each mount to watch. Fails without root (or without fanotify).
    pub fn new() -> io::Result<Fan> {
        let fd = check(unsafe {
            libc::fanotify_init(
                FAN_CLOEXEC | FAN_UNLIMITED_QUEUE | FAN_REPORT_DFID_NAME,
                (libc::O_RDONLY | libc::O_LARGEFILE) as u32,
            )
        })?;
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Fan {
            fd,
            mounts: Vec::new(),
            unwatched: Vec::new(),
        })
    }

    /// A filesystem-wide mark on `path`, or on `dirfd` itself when there's no path.
    fn mark(&self, dirfd: i32, path: Option<&Path>) -> io::Result<()> {
        let path = path.map(cpath);
        check(unsafe {
            libc::fanotify_mark(
                self.fd.as_raw_fd(),
                FAN_MARK_ADD | FAN_MARK_FILESYSTEM,
                WATCH,
                dirfd,
                path.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            )
        })?;
        Ok(())
    }

    fn watch(&self, m: &Path) -> io::Result<Watched> {
        let path = m.to_path_buf();
        match self.mark(libc::AT_FDCWD, Some(m)) {
            Ok(()) => Ok(Watched {
                fsid: fsid(m)?,
                path,
                shared: false,
            }),
            // a btrfs subvolume: mark the filesystem at its top level, which covers every subvolume
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                let wrap = |what: &str, e: io::Error| io::Error::new(e.kind(), format!("a subvolume, and {what} its filesystem's top level failed: {e}"));
                let top = top_level(m).map_err(|e| wrap("opening", e))?;
                self.mark(top.as_raw_fd(), None).map_err(|e| wrap("watching", e))?;
                Ok(Watched {
                    fsid: fsid_of(&top)?,
                    path,
                    shared: true,
                })
            }
            Err(e) => Err(e),
        }
    }

    /// Watch a filesystem (at start, or a drive that was just mounted). On an error the mount
    /// goes on the `unwatched` list instead; the caller logs it and still indexes the mount.
    pub fn add(&mut self, m: &Path) -> io::Result<()> {
        // marking again is a no-op in the kernel; keep one entry here too (a rescan re-syncs mounts)
        self.forget(m);
        if std::env::var_os("KESTREL_TEST_UNWATCHED").is_some_and(|t| t == m.as_os_str()) {
            // test hook: pretend this mount can't be watched, to exercise the timed re-listing
            self.unwatched.push(m.to_path_buf());
            return Err(io::Error::from_raw_os_error(libc::ENODEV));
        }
        match self.watch(m) {
            Ok(w) => {
                self.mounts.push(w);
                Ok(())
            }
            Err(e) => {
                self.unwatched.push(m.to_path_buf());
                Err(e)
            }
        }
    }

    /// The kernel drops the mark itself on unmount; just forget the path.
    pub fn forget(&mut self, m: &Path) {
        self.mounts.retain(|w| w.path != m);
        self.unwatched.retain(|p| p != m);
    }

    /// Mounts with no live events.
    pub fn unwatched(&self) -> &[PathBuf] {
        &self.unwatched
    }

    pub fn raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    /// Block until events arrive; returns one buffer's worth.
    pub fn read(&self) -> io::Result<Vec<Event>> {
        let mut buf = vec![0u8; 256 * 1024];
        let n = loop {
            let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n >= 0 {
                break n as usize;
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        let mut events = Vec::new();
        let mut off = 0;
        // struct fanotify_event_metadata { u32 event_len; u8 vers, reserved; u16 metadata_len; u64 mask; i32 fd, pid; }
        while off + 24 <= n {
            let ev = &buf[off..];
            let event_len = u32::from_ne_bytes(ev[0..4].try_into().unwrap()) as usize;
            let meta_len = u16::from_ne_bytes(ev[6..8].try_into().unwrap()) as usize;
            let mask = u64::from_ne_bytes(ev[8..16].try_into().unwrap());
            if event_len < 24 || off + event_len > n {
                break;
            }
            if mask & FAN_Q_OVERFLOW != 0 {
                events.push(Event::Overflow);
            } else {
                match self.resolve(&ev[meta_len..event_len]) {
                    // test hook (smoke-live.sh): pretend events for matching paths were lost
                    Resolved::Path(p) if test_lose().is_some_and(|t| p.as_os_str().as_bytes().windows(t.len()).any(|w| w == t.as_bytes())) => {
                        events.push(Event::Lost)
                    }
                    Resolved::Path(p) => events.push(Event::Path(p, mask & (FAN_CREATE | FAN_MOVED_TO) != 0)),
                    Resolved::Lost => events.push(Event::Lost),
                    Resolved::Skip => {}
                }
            }
            off += event_len;
        }
        Ok(events)
    }

    /// Info records: { u8 type; u8 pad; u16 len; fsid[2]; struct file_handle { u32 bytes; i32 type; u8 h[] }; name\0 }
    fn resolve(&self, mut info: &[u8]) -> Resolved {
        while info.len() >= 4 {
            let (ty, len) = (info[0], u16::from_ne_bytes([info[2], info[3]]) as usize);
            if len < 4 || len > info.len() {
                return Resolved::Lost;
            }
            let rec = &info[..len];
            info = &info[len..];
            if ty != FAN_EVENT_INFO_TYPE_DFID_NAME || rec.len() < 20 {
                continue;
            }
            let fsid = [
                i32::from_ne_bytes(rec[4..8].try_into().unwrap()),
                i32::from_ne_bytes(rec[8..12].try_into().unwrap()),
            ];
            let hbytes = u32::from_ne_bytes(rec[12..16].try_into().unwrap()) as usize;
            let hend = 20 + hbytes;
            if hend > rec.len() {
                return Resolved::Lost;
            }
            let name = &rec[hend..];
            let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
            // copy the handle into 4-byte-aligned storage for the syscall
            let mut handle = vec![0u32; hend.div_ceil(4)];
            unsafe { std::ptr::copy_nonoverlapping(rec[12..hend].as_ptr(), handle.as_mut_ptr().cast::<u8>(), hend - 12) };
            // one mount per fsid, except btrfs subvolumes, which share theirs: there the first
            // mount the folder really lies under wins. No mount at all = a drive just unmounted.
            let mut lost = false;
            for w in self.mounts.iter().filter(|w| w.fsid == fsid) {
                match try_mount(w, &handle) {
                    Tried::Dir(dir) => {
                        return Resolved::Path(if name.is_empty() || name == b"." {
                            dir
                        } else {
                            dir.join(OsStr::from_bytes(name))
                        });
                    }
                    Tried::Lost => lost = true,
                    Tried::Gone | Tried::NotHere => {}
                }
            }
            return if lost { Resolved::Lost } else { Resolved::Skip };
        }
        Resolved::Skip
    }
}

/// Turn an event's folder handle into a path through one mount of its filesystem.
fn try_mount(w: &Watched, handle: &[u32]) -> Tried {
    use std::os::unix::fs::MetadataExt;
    // a real (non-O_PATH) fd: open_by_handle_at rejects O_PATH mount fds with EBADF.
    // Opened per event and closed right after, so a USB drive can still be unmounted.
    let mfd = match check(unsafe { libc::open(cpath(&w.path).as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) }) {
        Ok(fd) => unsafe { OwnedFd::from_raw_fd(fd) },
        Err(e) => {
            warn_once("open mount", &e);
            return Tried::Lost;
        }
    };
    let dfd = unsafe { libc::syscall(libc::SYS_open_by_handle_at, mfd.as_raw_fd(), handle.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if dfd < 0 {
        // ESTALE: directory already gone; its own parent's event covers it. Anything else
        // (e.g. ENOMEM seen during a build churning temp folders) loses the event.
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESTALE) {
            return Tried::Gone;
        }
        warn_once("open_by_handle_at", &e);
        return Tried::Lost;
    }
    let dfd = unsafe { OwnedFd::from_raw_fd(dfd as i32) };
    let link = format!("/proc/self/fd/{}", dfd.as_raw_fd());
    let Ok(dir) = std::fs::read_link(&link) else {
        return Tried::Lost;
    };
    if dir.as_os_str().as_bytes().ends_with(b" (deleted)") {
        return Tried::Gone;
    }
    if w.shared {
        // a folder in another subvolume opens through this mount too, but its path then reads
        // from the filesystem's top level ("/home/alex" for the folder mounted at "/home/alex",
        // or just as well "/@home/alex"): only a path that leads back to the same folder is real
        match (std::fs::metadata(&dir), std::fs::metadata(&link)) {
            (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino() => {}
            _ => return Tried::NotHere,
        }
    }
    Tried::Dir(dir)
}
