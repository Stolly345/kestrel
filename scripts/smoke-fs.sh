#!/usr/bin/env bash
# Filesystem smoke test: live updates on the disks that can't take a plain fanotify mark.
#   - btrfs subvolumes (Fedora's and openSUSE's default layout): watched through the top level
#   - NTFS through ntfs-3g (FUSE): can't be watched, so it's listed again on a timer
#   - ext4 beside them: still watched the plain way
# Runs the release daemon as root in a throwaway privileged container on loop images, so it needs
# no sudo and touches no real disk: scripts/smoke-fs.sh   (after `cargo build --release`)
# The host needs docker (or podman) and the btrfs and fuse kernel modules.
set -u
if [ "${1:-}" != --inside ]; then
  cd "$(dirname "$0")/.."
  [ -x target/release/kestrel-indexd ] && [ -x target/release/ks ] || { echo "cargo build --release first"; exit 1; }
  run=$(command -v docker || command -v podman) || { echo "needs docker or podman"; exit 1; }
  # /dev from the host: loop devices made inside wouldn't show up in a container's own /dev
  exec "$run" run --rm --privileged -v /dev:/dev -v "$PWD:/src:ro" ubuntu:26.04 /src/scripts/smoke-fs.sh --inside
fi

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq 2>/dev/null  # a mirror mid-sync fails one index; the install below is what must work
apt-get install -y -qq --no-install-recommends btrfs-progs ntfs-3g e2fsprogs kmod >/dev/null || { echo "FAIL apt"; exit 1; }
B=/src/target/release
export KESTREL_SOCK=/tmp/kestrel-fs.sock
W=/work; mkdir -p $W /fs/sys /fs/users /fs/data /fs/win /fs/plain /top
# /dev is the host's, so a loop device left attached outlives the container (and shows up as a
# drive on the desktop): detach every one backed by this run's images, found by their path, since
# loop() runs in a subshell and can't keep a list
cleanup() {
  kill "${PID:-}" 2>/dev/null; sleep 0.5
  for m in /fs/sys /fs/users /fs/data /fs/win /fs/plain /top; do umount "$m" 2>/dev/null; done
  for l in $(losetup -a | grep "($W/" | cut -d: -f1); do losetup -d "$l"; done
}
trap cleanup EXIT
loop() { truncate -s "$2" "$W/$1" && losetup --find --show "$W/$1"; }

# btrfs laid out like Fedora: nothing mounts the top level, only subvolumes. "home" is mounted at
# /fs/users on purpose: a path read off the top level ("/home/...") would be wrong there.
BT=$(loop btrfs.img 256M) && mkfs.btrfs -q -f "$BT" && mount "$BT" /top || { echo "FAIL can't make a btrfs disk (is the btrfs module there?)"; exit 1; }
btrfs subvolume create /top/root >/dev/null; btrfs subvolume create /top/home >/dev/null; btrfs subvolume create /top/data >/dev/null
mkdir -p /top/root/etc /top/home/alex; touch /top/root/etc/old-sys.txt /top/home/alex/old-home.txt /top/data/old-data.txt
umount /top
mount -o subvol=root "$BT" /fs/sys && mount -o subvol=home "$BT" /fs/users || { echo "FAIL subvolume mounts"; exit 1; }
NT=$(loop ntfs.img 64M) && mkntfs -q -F -Q "$NT" && mount -t ntfs-3g "$NT" /fs/win || { echo "FAIL can't make an NTFS disk (is the fuse module there?)"; exit 1; }
touch /fs/win/old-win.txt
EX=$(loop ext4.img 64M) && mkfs.ext4 -q -F "$EX" && mount "$EX" /fs/plain || { echo "FAIL ext4"; exit 1; }

# the container's own files (and this repo) sit on the host's disk: keep the daemon off it
mkdir -p /etc/kestrel
printf '%s\n' /etc/hosts /etc/hostname /etc/resolv.conf /src > /etc/kestrel/excludes
# with only the capabilities packaging/kestrel-indexd.service leaves it
KESTREL_STATE=/tmp/kestrel-fs-state/index.bin KESTREL_UNWATCHED_SECS=3 \
  setpriv --bounding-set=-all,+sys_admin,+dac_read_search,+setuid,+setgid --inh-caps=-all \
  "$B/kestrel-indexd" 2>/tmp/kestrel-fs.log &
PID=$!
for _ in $(seq 60); do grep -q indexed /tmp/kestrel-fs.log && break; [ -d /proc/$PID ] || break; sleep 0.5; done
cat /tmp/kestrel-fs.log
fails=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fails=$((fails+1)); }
[ -d /proc/$PID ] && ok "daemon starts with btrfs subvolumes and a FUSE disk mounted" || { bad "daemon exited"; exit 1; }
count() { "$B/ks" "$1" 2>/dev/null | grep -c .; }
check() { # desc query expected-count [seconds to wait, default 1]
  local n=$(( ${4:-1} * 4 )) got
  for _ in $(seq $n); do got=$(count "$2"); [ "$got" = "$3" ] && { ok "$1"; return; }; sleep 0.25; done
  bad "$1: '$2' gave $got, want $3"
}
grep -q "/fs/sys: can't be watched\|/fs/users: can't be watched" /tmp/kestrel-fs.log && bad "btrfs subvolumes fell back to timed listing" || ok "btrfs subvolumes are watched live"
grep -q "/fs/win: can't be watched" /tmp/kestrel-fs.log && ok "the FUSE disk is named in the log as not watchable" || bad "no log line for the FUSE disk"
grep -q subvolid=5 /proc/self/mounts && bad "the top-level mount leaked into the mount table" || ok "no top-level mount left behind"

check "first scan: btrfs /"     /fs/sys/etc/old-sys.txt 1
check "first scan: btrfs home"  /fs/users/alex/old-home.txt 1
check "first scan: ntfs"        /fs/win/old-win.txt 1

touch /fs/sys/etc/new-sys.txt;            check "btrfs /: create"           /fs/sys/etc/new-sys.txt 1
touch /fs/users/alex/new-home.txt;        check "btrfs home: create"        /fs/users/alex/new-home.txt 1
                                          check "btrfs home: one path only" new-home.txt 1
mkdir -p /fs/users/alex/a/b; touch /fs/users/alex/a/b/deep.rs
                                          check "btrfs home: new tree"      /fs/users/alex/a/b/deep.rs 1
mv /fs/users/alex/a /fs/users/alex/z;     check "btrfs home: rename (new)"  /fs/users/alex/z/b/deep.rs 1
                                          check "btrfs home: rename (old)"  /fs/users/alex/a/b/deep.rs 0
echo hi > /fs/users/alex/new-home.txt;    check "btrfs home: modify"        "/fs/users/alex/new-home.txt size:3" 1
rm -r /fs/users/alex/z;                   check "btrfs home: delete"        /fs/users/alex/z/b/deep.rs 0
# a subvolume nothing mounts changes too (snapshots do): its events must not land anywhere
mount "$BT" /top && touch /top/data/unmounted-only.txt && umount /top
                                          check "btrfs: unmounted subvolume stays out" unmounted-only.txt 0
touch /fs/plain/new-plain.txt;            check "ext4: create"              /fs/plain/new-plain.txt 1

# a subvolume mounted while the daemon runs
mount -o subvol=data "$BT" /fs/data;      check "btrfs: subvolume mounted later is indexed" /fs/data/old-data.txt 1 5
touch /fs/data/new-data.txt;              check "btrfs: and watched"        /fs/data/new-data.txt 1
if umount /fs/data; then ok "btrfs: subvolume unmounts (daemon doesn't hold it busy)"; else bad "umount /fs/data: busy"; fi
                                          check "btrfs: dropped when unmounted" under:/fs/data 0 5
touch /fs/users/alex/after-umount.txt;    check "btrfs home: still live after the other left" /fs/users/alex/after-umount.txt 1

# no events from FUSE: found by the next timed listing (3 s here, 10 min installed)
touch /fs/win/new-win.txt;                check "ntfs: create, found by the timed listing" /fs/win/new-win.txt 1 15
rm /fs/win/old-win.txt;                   check "ntfs: delete, found by the timed listing" /fs/win/old-win.txt 0 15
                                          check "ntfs: listed once, not twice" under:/fs/win 1 1
[ -d /proc/$PID ] && ok "daemon still running" || bad "daemon died"
grep -i "lost\|failed" /tmp/kestrel-fs.log
[ $fails = 0 ] && echo "ALL OK" || { echo "$fails FAILED"; exit 1; }
