//! Places, bookmarks (shared with Nautilus via ~/.config/gtk-3.0/bookmarks) and devices.

use crate::browser::Loc;
use adw::prelude::*;
use gtk::gdk;
use gtk::{gio, glib};
use std::path::PathBuf;
use std::rc::Rc;

pub fn bookmarks_file() -> PathBuf {
    glib::user_config_dir().join("gtk-3.0/bookmarks")
}

/// (uri, label) pairs; label defaults to the folder name.
pub fn bookmarks() -> Vec<(String, String)> {
    std::fs::read_to_string(bookmarks_file())
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (uri, name) = l.split_once(' ').unwrap_or((l, ""));
            let name = if name.is_empty() {
                gio::File::for_uri(uri)
                    .basename()
                    .map(|b| b.to_string_lossy().into_owned())
                    .unwrap_or_else(|| uri.into())
            } else {
                name.into()
            };
            (uri.to_string(), name)
        })
        .collect()
}

pub fn add_bookmark(f: &gio::File) -> std::io::Result<()> {
    let uri = f.uri().to_string();
    if bookmarks().iter().any(|(u, _)| *u == uri) {
        return Ok(());
    }
    let p = bookmarks_file();
    std::fs::create_dir_all(p.parent().unwrap())?;
    use std::io::Write;
    writeln!(std::fs::OpenOptions::new().create(true).append(true).open(p)?, "{uri}")
}

/// Add `f` (if it isn't there yet) and place it just before `before`, or last. Lines Kestrel
/// doesn't show (places such as Documents, which Nautilus also keeps here) stay where they were.
pub fn place_bookmark(uri: &str, before: Option<&str>) -> std::io::Result<()> {
    let p = bookmarks_file();
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(p, reorder(&text, uri, before))
}

/// The bookmarks file with the line for `uri` moved (or added) before the line for `before`.
fn reorder(text: &str, uri: &str, before: Option<&str>) -> String {
    let is = |l: &str, u: &str| l.split_once(' ').map_or(l, |(a, _)| a) == u;
    let mut lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let line = match lines.iter().position(|l| is(l, uri)) {
        Some(i) => lines.remove(i),
        None => uri,
    };
    let at = before.and_then(|b| lines.iter().position(|l| is(l, b))).unwrap_or(lines.len());
    lines.insert(at, line);
    lines.join("\n") + "\n"
}

/// Saved searches and search history: one query per line under ~/.config/kestrel/.
pub fn read_lines(name: &str) -> Vec<String> {
    std::fs::read_to_string(glib::user_config_dir().join("kestrel").join(name))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect()
}

fn write_lines(name: &str, lines: &[String]) {
    let p = glib::user_config_dir().join("kestrel").join(name);
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let _ = std::fs::write(p, lines.join("\n") + "\n");
}

/// Most recent first, de-duplicated, capped.
pub fn remember_search(q: &str) {
    let q = q.trim();
    if q.is_empty() {
        return;
    }
    let mut h = read_lines("history");
    h.retain(|x| x != q);
    h.insert(0, q.to_string());
    h.truncate(50);
    write_lines("history", &h);
}

pub fn save_search(q: &str) {
    let mut s = read_lines("searches");
    if !s.iter().any(|x| x == q) {
        s.push(q.to_string());
        write_lines("searches", &s);
    }
}

pub fn forget_search(q: &str) {
    let mut s = read_lines("searches");
    s.retain(|x| x != q);
    write_lines("searches", &s);
}

/// Re-run icon-button labelling when a refresh finishes (on drop, after the rows are built).
struct Relabel(gtk::Widget);

impl Drop for Relabel {
    fn drop(&mut self) {
        crate::label_icon_buttons(&self.0);
        // the section heading just above the list: no heading over an empty list
        if let Some(h) = self.0.prev_sibling() {
            h.set_visible(self.0.first_child().is_some());
        }
    }
}

pub type DropFn = Rc<dyn Fn(gdk::DragAction, Vec<gio::File>, gio::File)>;

/// Let files be dropped onto a sidebar row (a folder, a drive, or the trash).
/// Holding the drag over the row opens that place (`nav`), so the drop can go to a folder inside it.
fn droppable(r: &gtk::ListBoxRow, target: gio::File, drop: &DropFn, nav: &Rc<dyn Fn(Loc)>) {
    let dt = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let (drop, to) = (drop.clone(), target.clone());
    dt.connect_drop(move |t, v, _, _| {
        let Ok(list) = v.get::<gdk::FileList>() else { return false };
        let actions = crate::fileops::drop_intent(t);
        drop(actions, list.files(), to.clone());
        true
    });
    if !target.has_uri_scheme("trash") {
        let nav = nav.clone();
        crate::browser::spring_loaded(&dt, move || nav(Loc::Dir(target.clone())));
    }
    r.add_controller(dt);
}

/// A bookmark row can be dragged onto another bookmark to move it there. What's dragged is the
/// bookmark's URI as text, which the file views ignore (they take files).
fn reorderable(r: &gtk::ListBoxRow, uri: &str, changed: Rc<dyn Fn()>) {
    let ds = gtk::DragSource::builder().actions(gdk::DragAction::MOVE).build();
    let u = format!("{BOOKMARK}{uri}");
    ds.connect_prepare(move |_, _, _| Some(gdk::ContentProvider::for_value(&u.to_value())));
    let row = r.downgrade();
    ds.connect_drag_begin(move |ds, _| {
        if let Some(r) = row.upgrade() {
            ds.set_icon(Some(&gtk::WidgetPaintable::new(Some(&r))), 12, 12);
        }
    });
    r.add_controller(ds);
    let dt = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::MOVE);
    let me = uri.to_string();
    dt.connect_drop(move |_, v, _, _| {
        let Some(moved) = v.get::<String>().ok().and_then(|s| s.strip_prefix(BOOKMARK).map(String::from)) else {
            return false;
        };
        if moved == me || place_bookmark(&moved, Some(&me)).is_err() {
            return false;
        }
        // rebuilding the list destroys this row: do it once the drop has finished
        let changed = changed.clone();
        glib::idle_add_local_once(move || changed());
        true
    });
    r.add_controller(dt);
}

/// Marks dragged text as one of our bookmark rows (any other text dropped on a row is ignored).
const BOOKMARK: &str = "kestrel-bookmark:";

/// Is this GIO volume a loop device (a disk image, a snap)? Unmounted ones are noise in Devices.
fn is_loop(v: &gio::Volume) -> bool {
    v.identifier(gio::VOLUME_IDENTIFIER_KIND_UNIX_DEVICE).is_some_and(|d| d.starts_with("/dev/loop"))
}

pub struct Sidebar {
    searches: gtk::ListBox,
    pub root: gtk::ScrolledWindow,
    /// URIs already listed under places; bookmarks repeating them are skipped.
    place_uris: Vec<String>,
    bookmarks: gtk::ListBox,
    devices: gtk::ListBox,
    navigate: Rc<dyn Fn(Loc)>,
    /// Files dropped on a row: (drag actions, files, target location).
    drop: DropFn,
    _monitor: gio::VolumeMonitor,
}

fn row(icon: &str, label: &str) -> (gtk::ListBoxRow, gtk::Box) {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    b.append(&gtk::Image::from_icon_name(icon));
    b.append(
        &gtk::Label::builder()
            .label(label)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build(),
    );
    let r = gtk::ListBoxRow::builder().child(&b).build();
    r.set_tooltip_text(Some(label));
    (r, b)
}

/// A thin used-space bar under the row's name, and "X free of Y" as its tooltip. Asked
/// asynchronously: a dead network mount must never stall the sidebar.
// ponytail: read when the device list is (re)built, not live; poll if a filling disk should update it
fn usage_bar(row: &gtk::ListBoxRow, b: &gtk::Box, root: gio::File) {
    let Some(label) = b.first_child().and_then(|i| i.next_sibling()) else {
        return;
    };
    let col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(3)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    b.remove(&label);
    col.append(&label);
    let bar = gtk::LevelBar::builder().visible(false).height_request(4).build();
    bar.add_css_class("usage");
    col.append(&bar);
    b.insert_child_after(&col, b.first_child().as_ref());
    let row = row.downgrade();
    glib::spawn_future_local(async move {
        let Ok(fs) = root
            .query_filesystem_info_future("filesystem::size,filesystem::free", glib::Priority::LOW)
            .await
        else {
            return;
        };
        let (size, free) = (fs.attribute_uint64("filesystem::size"), fs.attribute_uint64("filesystem::free"));
        if size == 0 {
            return;
        }
        // accent colour, red past 90 % full (CSS in main.rs)
        for o in ["low", "high", "full"] {
            bar.remove_offset_value(Some(o));
        }
        bar.add_offset_value("used", 0.9);
        bar.add_offset_value("nearly-full", 1.0);
        bar.set_value(1.0 - free as f64 / size as f64);
        bar.set_visible(true);
        if let Some(r) = row.upgrade() {
            r.set_tooltip_text(Some(&format!("{} free of {}", glib::format_size(free), glib::format_size(size))));
        }
    });
}

fn section(title: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(title)
        .xalign(0.0)
        .css_classes(["heading", "dim-label"])
        .margin_start(12)
        .margin_top(12)
        .margin_bottom(2)
        .build()
}

fn listbox() -> gtk::ListBox {
    gtk::ListBox::builder()
        .css_classes(["navigation-sidebar"])
        .selection_mode(gtk::SelectionMode::None)
        .build()
}

/// Rows carry their target (a URI) as the widget name.
fn wire(lb: &gtk::ListBox, nav: &Rc<dyn Fn(Loc)>) {
    let nav = nav.clone();
    lb.connect_row_activated(move |_, r| {
        let name = r.widget_name();
        if name.contains(':') {
            nav(Loc::Dir(gio::File::for_uri(&name)));
        }
    });
}

impl Sidebar {
    pub fn new(navigate: Rc<dyn Fn(Loc)>, drop: DropFn) -> Rc<Sidebar> {
        let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let places = listbox();
        let home = glib::home_dir();
        let mut items: Vec<(&str, String, PathBuf)> = vec![("user-home-symbolic", "Home".into(), home.clone())];
        for (icon, d) in [
            ("user-desktop-symbolic", glib::UserDirectory::Desktop),
            ("folder-documents-symbolic", glib::UserDirectory::Documents),
            ("folder-download-symbolic", glib::UserDirectory::Downloads),
            ("folder-music-symbolic", glib::UserDirectory::Music),
            ("folder-pictures-symbolic", glib::UserDirectory::Pictures),
            ("folder-videos-symbolic", glib::UserDirectory::Videos),
        ] {
            if let Some(p) = glib::user_special_dir(d).filter(|p| *p != home && p.is_dir()) {
                items.push((icon, p.file_name().unwrap().to_string_lossy().into_owned(), p));
            }
        }
        let mut place_uris = Vec::new();
        for (icon, label, p) in items {
            let (r, _) = row(icon, &label);
            let f = gio::File::for_path(p);
            let uri = f.uri().to_string();
            r.set_widget_name(&uri);
            droppable(&r, f, &drop, &navigate);
            place_uris.push(uri);
            places.append(&r);
        }
        for (icon, label, uri) in [
            ("document-open-recent-symbolic", "Recent", "recent:///"),
            ("user-trash-symbolic", "Trash", "trash:///"),
            ("drive-harddisk-symbolic", "File System", "file:///"),
            ("network-workgroup-symbolic", "Network", "network:///"),
        ] {
            let (r, b) = row(icon, label);
            r.set_widget_name(uri);
            if uri == "file:///" {
                usage_bar(&r, &b, gio::File::for_uri(uri));
            }
            if uri.starts_with("trash:") || uri.starts_with("file:") {
                droppable(&r, gio::File::for_uri(uri), &drop, &navigate);
            }
            // File System and its free-space bar sit at the top, between Tags and Home
            if uri == "file:///" { places.prepend(&r) } else { places.append(&r) }
        }
        wire(&places, &navigate);
        let bookmarks = listbox();
        wire(&bookmarks, &navigate);
        let searches = listbox();
        let nav = navigate.clone();
        searches.connect_row_activated(move |_, r| nav(Loc::Search(r.widget_name().trim_start_matches("search:").to_string())));
        let devices = listbox();
        // one row of colour dots: click one to list every file with that tag (an index search)
        let tags = gtk::Box::builder().spacing(0).margin_start(8).margin_end(8).margin_bottom(4).build();
        for t in kestrel_index::TAGS {
            let b = crate::tags::dot_button(t, crate::tags::SIDEBAR);
            let nav = navigate.clone();
            let q = format!("tag:{t}");
            b.connect_clicked(move |_| nav(Loc::Search(q.clone())));
            // right-click (or long press): give the colour a name, so red can mean "Taxes"
            let rename = gtk::GestureClick::builder().button(3).build();
            let bb = b.clone();
            rename.connect_pressed(move |_, _, _, _| tag_name_popover(&bb, t));
            b.add_controller(rename);
            let press = gtk::GestureLongPress::new();
            let bb = b.clone();
            press.connect_pressed(move |_, _, _| tag_name_popover(&bb, t));
            b.add_controller(press);
            // and from the keyboard, like any context menu
            let keys = gtk::ShortcutController::new();
            let bb = b.clone();
            keys.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string("<Shift>F10|Menu"),
                Some(gtk::CallbackAction::new(move |_, _| {
                    tag_name_popover(&bb, t);
                    glib::Propagation::Stop
                })),
            ));
            b.add_controller(keys);
            tags.append(&b);
        }

        // tags first, then File System, Home…
        col.append(&section("Tags"));
        col.append(&tags);
        col.append(&places);
        // drop a folder on the heading to bookmark it (on a bookmark row, files go into that folder)
        let heading = section("Bookmarks");
        heading.set_tooltip_text(Some("Drop a folder here to bookmark it"));
        let weak: Rc<std::cell::RefCell<std::rc::Weak<Sidebar>>> = Rc::default();
        for target in [heading.clone().upcast::<gtk::Widget>(), bookmarks.clone().upcast()] {
            let dt = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::LINK);
            let (w, tw) = (weak.clone(), target.downgrade());
            dt.connect_drop(move |_, v, _, y| {
                let (Some(s), Ok(list)) = (w.borrow().upgrade(), v.get::<gdk::FileList>()) else { return false };
                // on the list: before the row under the pointer (only reached between rows, as
                // the rows themselves take file drops)
                let before = tw
                    .upgrade()
                    .and_downcast::<gtk::ListBox>()
                    .and_then(|lb| lb.row_at_y(y as i32))
                    .map(|r| r.widget_name().to_string());
                let mut added = false;
                for f in list.files() {
                    if f.query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE) == gio::FileType::Directory {
                        added |= place_bookmark(&f.uri(), before.as_deref()).is_ok();
                    }
                }
                if added {
                    glib::idle_add_local_once(move || s.refresh_bookmarks());
                }
                added
            });
            target.add_controller(dt);
        }
        col.append(&heading);
        col.append(&bookmarks);
        col.append(&section("Saved Searches"));
        col.append(&searches);
        col.append(&section("Devices"));
        col.append(&devices);
        let root = gtk::ScrolledWindow::builder()
            .child(&col)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();

        let monitor = gio::VolumeMonitor::get();
        let s = Rc::new(Sidebar {
            searches,
            root,
            place_uris,
            bookmarks,
            devices,
            navigate,
            drop,
            _monitor: monitor.clone(),
        });
        *weak.borrow_mut() = Rc::downgrade(&s);
        s.refresh_bookmarks();
        s.refresh_searches();
        s.refresh_devices();
        let w = Rc::downgrade(&s);
        let refresh = move || {
            if let Some(s) = w.upgrade() {
                s.refresh_devices();
            }
        };
        let r = refresh.clone();
        monitor.connect_mount_added(move |_, _| r());
        let r = refresh.clone();
        monitor.connect_mount_removed(move |_, _| r());
        let r = refresh.clone();
        monitor.connect_volume_added(move |_, _| r());
        monitor.connect_volume_removed(move |_, _| refresh());
        s
    }

    pub fn refresh_bookmarks(self: &Rc<Self>) {
        {
            let _relabel = Relabel(self.bookmarks.clone().upcast());
            while let Some(c) = self.bookmarks.first_child() {
                self.bookmarks.remove(&c);
            }
            let me = Rc::downgrade(self);
            let changed: Rc<dyn Fn()> = Rc::new(move || me.upgrade().into_iter().for_each(|s| s.refresh_bookmarks()));
            for (uri, name) in bookmarks().into_iter().filter(|(u, _)| !self.place_uris.contains(u)) {
                let (r, _) = row("folder-symbolic", &name);
                r.set_widget_name(&uri);
                droppable(&r, gio::File::for_uri(&uri), &self.drop, &self.navigate);
                reorderable(&r, &uri, changed.clone());
                self.bookmarks.append(&r);
            }
        }
        // the heading stays even with no bookmarks: it's where a folder is dropped to make one
        if let Some(h) = self.bookmarks.prev_sibling() {
            h.set_visible(true);
        }
    }

    pub fn refresh_searches(self: &Rc<Self>) {
        let _relabel = Relabel(self.searches.clone().upcast());
        while let Some(c) = self.searches.first_child() {
            self.searches.remove(&c);
        }
        for q in read_lines("searches") {
            let (r, b) = row("system-search-symbolic", &q);
            r.set_widget_name(&format!("search:{q}"));
            let btn = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .css_classes(["flat", "circular"])
                .tooltip_text("Forget this search")
                .build();
            let me = Rc::downgrade(self);
            btn.connect_clicked(move |_| {
                forget_search(&q);
                if let Some(s) = me.upgrade() {
                    s.refresh_searches();
                }
            });
            b.append(&btn);
            self.searches.append(&r);
        }
    }

    fn refresh_devices(&self) {
        let _relabel = Relabel(self.devices.clone().upcast());
        while let Some(c) = self.devices.first_child() {
            self.devices.remove(&c);
        }
        let monitor = gio::VolumeMonitor::get();
        for m in monitor.mounts() {
            if m.is_shadowed() {
                continue;
            }
            let (r, b) = row("drive-removable-media-symbolic", &m.name());
            if let Some(img) = b.first_child().and_downcast::<gtk::Image>() {
                img.set_from_gicon(&m.symbolic_icon());
            }
            if m.can_unmount() || m.can_eject() {
                let btn = gtk::Button::builder()
                    .icon_name("media-eject-symbolic")
                    .css_classes(["flat", "circular"])
                    .tooltip_text("Eject")
                    .build();
                let m2 = m.clone();
                btn.connect_clicked(move |btn| {
                    let op = gtk::MountOperation::new(btn.root().and_downcast::<gtk::Window>().as_ref());
                    let m = m2.clone();
                    glib::spawn_future_local(async move {
                        let _ = if m.can_eject() {
                            m.eject_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op)).await
                        } else {
                            m.unmount_with_operation_future(gio::MountUnmountFlags::NONE, Some(&op)).await
                        };
                    });
                });
                b.append(&btn);
            }
            let nav = self.navigate.clone();
            let root = m.root();
            // an archive reports itself 100% full; a bar there means nothing
            if !root.has_uri_scheme("archive") {
                usage_bar(&r, &b, root.clone());
            }
            let g = gtk::GestureClick::new();
            droppable(&r, root.clone(), &self.drop, &self.navigate);
            g.connect_released(move |_, _, _, _| nav(Loc::Dir(root.clone())));
            r.add_controller(g);
            self.devices.append(&r);
        }
        // plugged in but not mounted yet: click mounts, then opens
        for v in monitor.volumes() {
            if v.get_mount().is_some() || !v.can_mount() || is_loop(&v) {
                continue;
            }
            let (r, b) = row("drive-harddisk-symbolic", &v.name());
            if let Some(img) = b.first_child().and_downcast::<gtk::Image>() {
                img.set_from_gicon(&v.symbolic_icon());
            }
            b.set_opacity(0.7);
            let nav = self.navigate.clone();
            let g = gtk::GestureClick::new();
            g.connect_released(move |g, _, _, _| {
                let op = gtk::MountOperation::new(g.widget().and_then(|w| w.root()).and_downcast::<gtk::Window>().as_ref());
                let (v, nav) = (v.clone(), nav.clone());
                glib::spawn_future_local(async move {
                    if v.mount_future(gio::MountMountFlags::NONE, Some(&op)).await.is_ok()
                        && let Some(m) = v.get_mount()
                    {
                        nav(Loc::Dir(m.root()));
                    }
                });
            });
            r.add_controller(g);
            self.devices.append(&r);
        }
    }
}

/// "Name this tag": a small popover under a sidebar tag dot. Empty goes back to the colour's name.
fn tag_name_popover(dot: &gtk::Button, t: &'static str) {
    let entry = gtk::Entry::builder()
        .text(crate::tags::custom_name(t).unwrap_or_default())
        .placeholder_text("e.g. Taxes, Work, Keep")
        .activates_default(true)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(&format!("Name for the {t} tag"))]);
    let save = gtk::Button::builder().label("Save").css_classes(["suggested-action"]).build();
    let row = gtk::Box::builder().spacing(6).build();
    row.append(&entry);
    row.append(&save);
    let col = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    col.append(&gtk::Label::builder().label(format!("Name the {t} tag")).css_classes(["heading"]).xalign(0.0).build());
    col.append(&row);
    col.append(
        &gtk::Label::builder()
            .label(format!("Search it with tag:{t} or by its name. Leave empty to call it {t} again."))
            .css_classes(["dim-label", "caption"])
            .wrap(true)
            .max_width_chars(34)
            .xalign(0.0)
            .build(),
    );
    let pop = gtk::Popover::builder().child(&col).build();
    pop.set_parent(dot);
    pop.set_default_widget(Some(&save));
    let (p, e) = (pop.clone(), entry.clone());
    save.connect_clicked(move |_| {
        crate::tags::rename(t, &e.text());
        p.popdown();
    });
    pop.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    pop.popup();
    entry.grab_focus();
}

#[cfg(test)]
mod tests {
    #[test]
    fn bookmark_order() {
        let t = "file:///a\nfile:///b Bee\nfile:///c\n";
        assert_eq!(super::reorder(t, "file:///c", Some("file:///a")), "file:///c\nfile:///a\nfile:///b Bee\n");
        assert_eq!(super::reorder(t, "file:///b", None), "file:///a\nfile:///c\nfile:///b Bee\n");
        assert_eq!(super::reorder(t, "file:///new", Some("file:///b")), "file:///a\nfile:///new\nfile:///b Bee\nfile:///c\n");
        assert_eq!(super::reorder("", "file:///x", Some("file:///gone")), "file:///x\n");
    }
}
