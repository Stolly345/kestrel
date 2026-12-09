//! The column (Miller) view: one list per folder level, side by side.

use super::*;

impl Browser {
    // ── column (Miller) view ──

    pub(super) fn miller_reset(&self, root: &gio::File) {
        while let Some(c) = self.miller.first_child() {
            self.miller.remove(&c);
        }
        *self.miller_sel.borrow_mut() = None;
        self.miller_marks.borrow_mut().clear();
        self.miller_add(root.clone(), 0);
    }

    pub(super) fn miller_add(&self, dir: gio::File, depth: usize) {
        self.miller_truncate(depth);
        let dl = gtk::DirectoryList::new(Some(ATTRS), Some(&dir));
        let filt = gtk::FilterListModel::new(Some(dl), Some(self.filter.clone()));
        let sorter = gtk::CustomSorter::new(|a, b| {
            let (a, b) = (info_of(a), info_of(b));
            let ff = layout().1;
            cmp(
                (ff && !is_dirlike(a), a.display_name().to_lowercase()),
                (ff && !is_dirlike(b), b.display_name().to_lowercase()),
            )
        });
        let sorted = gtk::SortListModel::new(Some(filt), Some(sorter));
        let sel = gtk::SingleSelection::builder().model(&sorted).autoselect(false).can_unselect(true).build();
        sel.set_selected(gtk::INVALID_LIST_POSITION);
        let f = gtk::SignalListItemFactory::new();
        let me = self.me.clone();
        f.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            if let Some(b) = me.upgrade() {
                row.append(&b.miller_check(item));
                miller_drag(&row, item, &me);
            }
            row.append(&gtk::Image::builder().pixel_size(16).build());
            row.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .build(),
            );
            row.append(&gtk::Image::from_icon_name("go-next-symbolic"));
            item.set_child(Some(&row));
        });
        let me = self.me.clone();
        f.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().unwrap();
            let (Some(row), Some(info)) = (item.child(), item.item().and_downcast::<gio::FileInfo>()) else {
                return;
            };
            // the checkbox comes first when there is one (select mode's tick, see miller_check)
            let first = row.first_child();
            if let (Some(c), Some(b)) = (first.clone().and_downcast::<gtk::CheckButton>(), me.upgrade()) {
                c.set_active(b.miller_marked(&info));
            }
            let img = first
                .and_then(|w| if w.is::<gtk::CheckButton>() { w.next_sibling() } else { Some(w) })
                .and_downcast::<gtk::Image>()
                .unwrap();
            img.set_widget_name("");
            set_icon(&img, &info);
            img.set_pixel_size(16);
            crate::thumbs::load_into(&img, &info);
            img.next_sibling().and_downcast::<gtk::Label>().unwrap().set_text(&info.display_name());
            row.last_child().unwrap().set_opacity(if is_dirlike(&info) { 0.5 } else { 0.0 });
        });
        let lv = gtk::ListView::new(Some(sel.clone()), Some(f));
        lv.add_css_class("navigation-sidebar");
        let me = self.me.clone();
        sel.connect_selected_item_notify(move |s| {
            let (Some(b), Some(info)) = (me.upgrade(), s.selected_item().and_downcast::<gio::FileInfo>()) else {
                return;
            };
            let Some(f) = info_file(&info) else { return };
            *b.miller_sel.borrow_mut() = Some(info.clone());
            if is_dirlike(&info) {
                b.miller_add(nav_target(&info).unwrap_or(f), depth + 1);
            } else {
                b.miller_truncate(depth + 1);
            }
            b.notify_select();
        });
        let me = self.me.clone();
        lv.connect_activate(move |lv, pos| {
            let (Some(b), Some(info)) = (me.upgrade(), lv.model().and_then(|m| m.item(pos)).and_downcast::<gio::FileInfo>()) else {
                return;
            };
            b.open_info(&info);
        });
        // drop on a column's empty space (or a file in it): into the folder that column lists
        let dt = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
        let (me, d) = (self.me.clone(), dir.clone());
        dt.connect_drop(move |t, v, _, _| {
            let (Some(b), Ok(list)) = (me.upgrade(), v.get::<gdk::FileList>()) else {
                return false;
            };
            b.ops.drop_files(crate::fileops::drop_intent(t), list.files(), d.clone());
            true
        });
        dt.connect_motion(|t, _, _| drag_hint(t, None));
        let col = gtk::ScrolledWindow::builder()
            .child(&lv)
            .width_request(240)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .css_classes(["miller-col"])
            .build();
        col.add_controller(dt);
        self.miller.append(&col);
        // keep the newest column in view
        let sc = self.miller_scroll.clone();
        glib::idle_add_local_once(move || {
            let a = sc.hadjustment();
            a.set_value(a.upper() - a.page_size());
        });
    }

    /// Drop columns from `depth` rightwards.
    pub(super) fn miller_truncate(&self, depth: usize) {
        let mut c = self.miller.first_child();
        let mut i = 0;
        while let Some(w) = c {
            c = w.next_sibling();
            if i >= depth {
                self.miller.remove(&w);
            }
            i += 1;
        }
    }

    fn miller_marked(&self, info: &gio::FileInfo) -> bool {
        let f = info_file(info);
        self.miller_marks.borrow().iter().any(|m| match (info_file(m), &f) {
            (Some(a), Some(b)) => a.equal(b),
            _ => false,
        })
    }

    /// Select mode in the column view: a tick box per row. Ticked entries, from any column, are
    /// what Copy, Move, Trash and the rest act on, in place of the one highlighted row.
    fn miller_check(&self, item: &gtk::ListItem) -> gtk::CheckButton {
        let check = gtk::CheckButton::builder().visible(self.select_mode.get()).css_classes(["select-check"]).build();
        check.update_property(&[gtk::accessible::Property::Label("Select")]);
        let (iw, bw) = (item.downgrade(), self.me.clone());
        check.connect_toggled(move |c| {
            let (Some(it), Some(b)) = (iw.upgrade(), bw.upgrade()) else { return };
            let Some(info) = it.item().and_downcast::<gio::FileInfo>() else { return };
            if c.is_active() == b.miller_marked(&info) {
                return; // set while binding the row
            }
            if c.is_active() {
                b.miller_marks.borrow_mut().push(info);
            } else {
                let f = info_file(&info);
                b.miller_marks.borrow_mut().retain(|m| match (info_file(m), &f) {
                    (Some(a), Some(b)) => !a.equal(b),
                    _ => true,
                });
            }
            b.update_status();
            b.notify_select();
        });
        // the row selects on press (opening the next column): the tick box takes the press itself
        let g = gtk::GestureClick::new();
        g.connect_pressed(|g, _, _, _| {
            g.set_state(gtk::EventSequenceState::Claimed);
            if let Some(c) = g.widget().and_downcast::<gtk::CheckButton>() {
                c.set_active(!c.is_active());
            }
        });
        check.add_controller(g);
        self.checks.borrow_mut().push(check.downgrade());
        check
    }
}

/// Drag a column-view row out (the ticked entries if it's one of them, else just that row), and
/// drop onto a folder row to put files in that folder.
fn miller_drag(row: &gtk::Box, item: &gtk::ListItem, b: &Weak<Browser>) {
    let dragged = |b: &Browser, it: &gtk::ListItem| -> Vec<gio::FileInfo> {
        let Some(info) = it.item().and_downcast::<gio::FileInfo>() else { return vec![] };
        if b.miller_marked(&info) { b.miller_marks.borrow().clone() } else { vec![info] }
    };
    let ds = gtk::DragSource::builder().actions(gdk::DragAction::COPY | gdk::DragAction::MOVE).build();
    let (bw, iw) = (b.clone(), item.downgrade());
    ds.connect_prepare(move |_, _, _| {
        let files: Vec<gio::File> = dragged(&*bw.upgrade()?, &iw.upgrade()?).iter().filter_map(info_file).collect();
        (!files.is_empty()).then(|| gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()))
    });
    let (bw, iw) = (b.clone(), item.downgrade());
    ds.connect_drag_begin(move |_, drag| {
        if let (Some(b), Some(it)) = (bw.upgrade(), iw.upgrade()) {
            cells::drag_started(drag, &dragged(&b, &it));
        }
    });
    ds.connect_drag_end(|_, _, _| DRAG_FS.set(None));
    row.add_controller(ds);

    let dt = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let iw = item.downgrade();
    let folder = move || iw.upgrade().and_then(|it| it.item()).and_downcast::<gio::FileInfo>().filter(is_dirlike);
    let f = folder.clone();
    dt.connect_accept(move |_, _| f().is_some());
    let (bw, f) = (b.clone(), folder.clone());
    dt.connect_drop(move |t, v, _, _| {
        let (Some(b), Some(dest), Ok(list)) = (bw.upgrade(), f().and_then(|i| nav_target(&i)), v.get::<gdk::FileList>()) else {
            return false;
        };
        b.ops.drop_files(crate::fileops::drop_intent(t), list.files(), dest);
        true
    });
    dt.connect_motion(move |t, _, _| drag_hint(t, folder().and_then(|i| i.attribute_string("id::filesystem")).as_deref()));
    row.add_controller(dt);
}
