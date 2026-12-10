//! Main window: sidebar, the central search box, two tabbed panes, and every window action.

mod actions;
mod searchbar;

use crate::browser::{Browser, Loc, Mode, Scope};
use crate::fileops::{Op, Ops};
use crate::query_ui::{self, Group};
use crate::sidebar::{self, Sidebar};
use adw::prelude::*;
use gtk::{gdk, gio, glib};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

thread_local! {
    /// Every open tab, across windows; tabs can be dragged between panes and windows.
    static BROWSERS: RefCell<Vec<Rc<Browser>>> = RefCell::default();
    /// Every open window. Signal handlers only hold weak refs, so this is what keeps a `Win`
    /// alive; without it every button and shortcut silently did nothing once startup returned.
    static WINDOWS: RefCell<Vec<Rc<Win>>> = RefCell::default();
}

fn find(child: &gtk::Widget) -> Option<Rc<Browser>> {
    BROWSERS.with_borrow(|v| v.iter().find(|b| b.root.upcast_ref::<gtk::Widget>() == child).cloned())
}

fn unregister(child: &gtk::Widget) {
    BROWSERS.with_borrow_mut(|v| v.retain(|b| b.root.upcast_ref::<gtk::Widget>() != child));
}

#[derive(Serialize, Deserialize, Default)]
pub struct Session {
    pub left: Vec<String>,
    pub right: Vec<String>,
    pub dual: bool,
    pub hidden: bool,
    pub mode: String,
    pub size: (i32, i32),
    /// Preview pane open at quit (older session files lack it)
    #[serde(default)]
    pub preview: bool,
}

fn session_file() -> std::path::PathBuf {
    glib::user_config_dir().join("kestrel/session.json")
}

pub fn load_session() -> Option<Session> {
    serde_json::from_str(&std::fs::read_to_string(session_file()).ok()?).ok()
}

/// New ▸ documents: (action target, what it is, suggested name, blank contents). The order: plain text
/// first (written in most often, straight away), then Office in its own order, PDF last (usually
/// exported, rarely started blank). Office/PDF blanks come from scripts/make-templates.sh.
pub const NEW_DOCS: &[(&str, &str, &str, &[u8])] = &[
    ("txt", "Text Document", "New Document.txt", b""),
    ("md", "Markdown Document", "New Document.md", b""),
    ("docx", "Word Document", "New Document.docx", include_bytes!("../../../../packaging/templates/blank.docx")),
    ("xlsx", "Excel Spreadsheet", "New Spreadsheet.xlsx", include_bytes!("../../../../packaging/templates/blank.xlsx")),
    ("pptx", "PowerPoint Presentation", "New Presentation.pptx", include_bytes!("../../../../packaging/templates/blank.pptx")),
    ("pdf", "PDF Document", "New Document.pdf", include_bytes!("../../../../packaging/templates/blank.pdf")),
];

/// The New menu: folder and shortcuts (they organise, rather than hold content), then NEW_DOCS in
/// three sections: plain text, Office, PDF.
pub fn new_menu() -> gio::Menu {
    let m = gio::Menu::new();
    let s = gio::Menu::new();
    s.append(Some("Folder…"), Some("win.new-folder"));
    s.append(Some("Shortcut to File…"), Some("win.new-shortcut-file"));
    s.append(Some("Shortcut to Folder…"), Some("win.new-shortcut-folder"));
    m.append_section(None, &s);
    for ids in [&["txt", "md"][..], &["docx", "xlsx", "pptx"], &["pdf"]] {
        let s = gio::Menu::new();
        for (id, kind, _, _) in NEW_DOCS.iter().filter(|d| ids.contains(&d.0)) {
            s.append(Some(&format!("{kind}…")), Some(&format!("win.new-doc::{id}")));
        }
        m.append_section(None, &s);
    }
    m
}

/// Command-bar sizes by the bar's own width (sp), smallest first: (from this width, CSS size class,
/// names shown). Below the first: two compact rows. One row measures 583 px compact, 783 normal,
/// 1081 large; the names (Pin, Compress, Extract, View: the glyphs nobody can guess) add about
/// 200 px, so they appear at the default 1280 px window (bar ~1040) before the icons grow. Each step
/// leaves room for Extract; anything that still doesn't fit scrolls.
const BAR_SIZES: [(u32, &str, bool); 4] = [(630, "compact", false), (840, "", false), (1010, "", true), (1380, "large", true)];

pub struct Pane {
    pub root: gtk::Box,
    pub view: adw::TabView,
    bar: adw::TabBar,
}

impl Pane {
    fn new() -> Pane {
        let view = adw::TabView::builder().vexpand(true).build();
        // one tab, one pane: the strip only repeats the breadcrumb, so it hides (Ctrl+T still opens tabs)
        let bar = adw::TabBar::builder().view(&view).autohide(true).build();
        bar.set_end_action_widget(Some(
            &gtk::Button::builder()
                .icon_name("tab-new-symbolic")
                .action_name("win.new-tab")
                .tooltip_text("New tab (Ctrl+T)")
                .css_classes(["flat"])
                .build(),
        ));
        // drag files onto a tab: hovering switches to it (libadwaita does that), dropping on the
        // tab itself puts them in its folder. Shift/Ctrl can't be read here, so the usual rule
        // decides: move on the same disk, copy across.
        bar.setup_extra_drop_target(gdk::DragAction::COPY | gdk::DragAction::MOVE, &[gdk::FileList::static_type()]);
        bar.connect_extra_drag_drop(|_, page, value| {
            let (Some(b), Ok(list)) = (find(&page.child()), value.get::<gdk::FileList>()) else {
                return false;
            };
            let Some(dest) = b.dir() else { return false };
            b.ops.drop_files(gdk::DragAction::empty(), list.files(), dest);
            true
        });
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("pane");
        root.append(&bar);
        root.append(&view);
        Pane { root, view, bar }
    }

    pub fn current(&self) -> Option<Rc<Browser>> {
        find(&self.view.selected_page()?.child())
    }

    fn browsers(&self) -> Vec<Rc<Browser>> {
        (0..self.view.n_pages()).filter_map(|i| find(&self.view.nth_page(i).child())).collect()
    }
}

/// The search box in the middle of the header, with its scope selector and history.
struct SearchBar {
    entry: gtk::SearchEntry,
    scope: gtk::DropDown,
    /// Recent searches (empty box) or completions (while typing).
    history: gtk::Popover,
    /// Completions currently offered; Tab takes the first.
    suggestions: RefCell<Vec<String>>,
    /// Filter chips under the header, shown while searching.
    chips: gtk::Revealer,
    chip_btns: Vec<(Group, gtk::MenuButton)>,
    /// Set while the window itself writes into the entry/dropdown (tab switch), so that isn't a search.
    setting: Cell<bool>,
    debounce: RefCell<Option<glib::SourceId>>,
}

pub struct Win {
    pub window: adw::ApplicationWindow,
    pub panes: [Pane; 2],
    active: Cell<usize>,
    pub ops: Rc<Ops>,
    bar: SearchBar,
    back_btn: gtk::Button,
    fwd_btn: gtk::Button,
    up_btn: gtk::Button,
    item_menu: gio::MenuModel,
    bg_menu: gio::MenuModel,
    pub sidebar: Rc<Sidebar>,
    preview: crate::preview::Preview,
    term: Rc<crate::term::Term>,
    show_hidden: Cell<bool>,
    select_mode: Cell<bool>,
    me: Weak<Win>,
}

fn menus() -> (gio::Menu, gio::Menu) {
    let item = gio::Menu::new();
    let s = gio::Menu::new();
    s.append(Some("Open"), Some("win.open"));
    s.append(Some("Open With…"), Some("win.open-with"));
    s.append(Some("Set Default App…"), Some("win.set-default-app"));
    s.append(Some("Open in New Tab"), Some("win.open-tab"));
    s.append(Some("Open in Other Pane"), Some("win.open-other"));
    s.append(Some("Open File Location"), Some("win.locate"));
    item.append_section(None, &s);
    let s = gio::Menu::new();
    s.append(Some("Cut"), Some("win.cut"));
    s.append(Some("Copy"), Some("win.copy"));
    s.append(Some("Copy To…"), Some("win.copy-to"));
    s.append(Some("Move To…"), Some("win.move-to"));
    s.append(Some("Copy to Other Pane"), Some("win.copy-other"));
    s.append(Some("Move to Other Pane"), Some("win.move-other"));
    s.append(Some("New Folder with Selection…"), Some("win.new-folder-with"));
    item.append_section(None, &s);
    let s = gio::Menu::new();
    s.append(Some("Select All of This Type"), Some("win.select-same-type"));
    item.append_section(None, &s);
    let s = gio::Menu::new();
    s.append(Some("Restore"), Some("win.restore"));
    s.append(Some("Rename…"), Some("win.rename"));
    s.append(Some("Move to Trash"), Some("win.trash"));
    s.append(Some("Delete Permanently…"), Some("win.delete"));
    item.append_section(None, &s);
    let s = gio::Menu::new();
    // colour dots, one click to tag (Browser adds the widget for this "custom" slot)
    let tags = gio::MenuItem::new(None, None);
    tags.set_attribute_value("custom", Some(&"tags".to_variant()));
    s.append_item(&tags);
    s.append(Some("Compress…"), Some("win.compress"));
    s.append(Some("Extract Here"), Some("win.extract"));
    s.append(Some("Extract To…"), Some("win.extract-to"));
    s.append(Some("Browse Archive"), Some("win.browse-archive"));
    item.append_section(None, &s);
    let s = gio::Menu::new();
    crate::scripts::watch(&s);
    item.append_section(None, &s);
    let s = gio::Menu::new();
    s.append(Some("Copy Path"), Some("win.copy-path"));
    s.append(Some("Open in Terminal"), Some("win.terminal"));
    s.append(Some("Properties"), Some("win.properties"));
    item.append_section(None, &s);

    let bg = gio::Menu::new();
    let s = gio::Menu::new();
    s.append_submenu(Some("New"), &new_menu());
    s.append(Some("Paste"), Some("win.paste"));
    s.append(Some("Select Matching…"), Some("win.select-matching"));
    s.append(Some("Empty Trash…"), Some("win.empty-trash"));
    bg.append_section(None, &s);
    let s = gio::Menu::new();
    s.append(Some("Show Hidden Files"), Some("win.show-hidden"));
    s.append(Some("Add to Bookmarks"), Some("win.add-bookmark"));
    s.append(Some("Open in Terminal"), Some("win.terminal"));
    s.append(Some("Properties"), Some("win.properties"));
    bg.append_section(None, &s);
    (item, bg)
}

impl Win {
    pub fn new(app: &adw::Application, left: Vec<Loc>, right: Vec<Loc>, dual: bool) -> Rc<Win> {
        let w = Rc::new_cyclic(|me| Win::build(app, me.clone()));
        WINDOWS.with_borrow_mut(|v| v.push(w.clone()));
        w.wire();
        for l in left {
            w.add_tab(0, l, true);
        }
        for l in right {
            w.add_tab(1, l, true);
        }
        w.set_dual(dual);
        w.update();
        w
    }

    fn build(app: &adw::Application, me: Weak<Win>) -> Win {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .default_width(1280)
            .default_height(760)
            .title("Kestrel")
            .build();
        crate::glass::attach(&window);
        let toasts = adw::ToastOverlay::new();
        let ops = Ops::new(toasts.clone());
        crate::update::check(toasts.clone());
        let (item_menu, bg_menu) = menus();

        let nav_me = me.clone();
        let drop_ops = ops.clone();
        let sidebar = Sidebar::new(
            Rc::new(move |loc| {
                if let Some(w) = nav_me.upgrade() {
                    w.go(loc);
                }
            }),
            Rc::new(move |actions, files, target| {
                if target.uri_scheme().as_deref() == Some("trash") {
                    drop_ops.trash(files);
                } else {
                    drop_ops.drop_files(actions, files, target);
                }
            }),
        );

        let panes = [Pane::new(), Pane::new()];
        let paned = gtk::Paned::builder()
            .start_child(&panes[0].root)
            .end_child(&panes[1].root)
            .wide_handle(true)
            .shrink_start_child(false)
            .shrink_end_child(false)
            .build();
        let preview = crate::preview::Preview::new();
        let content = gtk::Paned::builder()
            .start_child(&paned)
            .end_child(&preview.root)
            .shrink_end_child(false)
            .resize_end_child(false)
            .build();

        // the search box: centred, always visible, focused on launch
        let entry = gtk::SearchEntry::builder()
            .placeholder_text("Search files…   e.g. invoice ext:pdf dm:thismonth")
            .hexpand(true)
            .width_request(160)
            .css_classes(["main-search"])
            .build();
        let scope = gtk::DropDown::from_strings(&Scope::ALL.map(|s| s.label()));
        scope.set_tooltip_text(Some("What to search"));
        let row = gtk::Box::builder().spacing(6).hexpand(true).css_classes(["search-row"]).build();
        row.append(&entry);
        let history = gtk::Popover::builder().autohide(false).has_arrow(false).halign(gtk::Align::Start).build();
        history.set_parent(&entry);
        let scope_w = scope.clone();
        let entry_w = entry.clone();

        // filter chips: each edits its own tokens in the query text, so chips and syntax never disagree
        let chip_box = gtk::Box::builder().spacing(6).css_classes(["chip-bar"]).build();
        chip_box.append(&gtk::Label::builder().label("Filter").css_classes(["dim-label"]).build());
        let mut chip_btns = Vec::new();
        for (g, action) in [(Group::Type, "chip-type"), (Group::Date, "chip-date"), (Group::Size, "chip-size")] {
            let m = gio::Menu::new();
            for (tok, label) in query_ui::options(g) {
                m.append(Some(label), Some(&format!("win.{action}::{tok}")));
            }
            let b = gtk::MenuButton::builder().menu_model(&m).css_classes(["chip"]).always_show_arrow(true).build();
            chip_box.append(&b);
            chip_btns.push((g, b));
        }
        chip_box.append(
            &gtk::Button::builder()
                .label("Clear filters")
                .action_name("win.chip-clear")
                .css_classes(["flat", "chip-clear"])
                .build(),
        );
        let chips = gtk::Revealer::builder().child(&chip_box).reveal_child(false).build();
        let sc = gtk::ShortcutController::new();
        sc.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new("win.clear-search")),
        ));
        chip_box.add_controller(sc);

        entry.update_property(&[gtk::accessible::Property::Label("Search files")]);
        scope.update_property(&[gtk::accessible::Property::Label("Search scope")]);
        let bar = SearchBar {
            entry,
            scope,
            history,
            suggestions: RefCell::default(),
            chips,
            chip_btns,
            setting: Cell::new(false),
            debounce: RefCell::default(),
        };

        // the whole row is one title widget: AdwHeaderBar centres a title between equal-width sides, so a
        // search box there could never reach the up arrow. Here it fills from the arrows to the end buttons.
        let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
        let hrow = gtk::Box::builder().spacing(6).hexpand(true).build();
        let ends = gtk::Box::builder().spacing(6).build();
        header.set_title_widget(Some(&hrow));
        let start_controls = gtk::WindowControls::new(gtk::PackType::Start);
        hrow.append(&start_controls);
        let c = gtk::WindowControls::new(gtk::PackType::End);
        c.bind_property("empty", &c, "visible").invert_boolean().sync_create().build();
        ends.append(&c);
        let btn = |icon: &str, action: &str, tip: &str| gtk::Button::builder().icon_name(icon).action_name(action).tooltip_text(tip).build();
        let back_btn = btn("go-previous-symbolic", "win.back", "Back (Alt+Left)");
        let fwd_btn = btn("go-next-symbolic", "win.forward", "Forward (Alt+Right)");
        let up_btn = btn("go-up-symbolic", "win.up", "Up (Alt+Up)");
        let split = adw::OverlaySplitView::new();
        window.add_action(&gio::PropertyAction::new("sidebar", &split, "show-sidebar"));
        let side_btn = || {
            gtk::ToggleButton::builder()
                .icon_name("sidebar-show-symbolic")
                .tooltip_text("Sidebar (F9)")
                .action_name("win.sidebar")
                .build()
        };
        // top-left corner: in the sidebar's own header, and in the content header only while the
        // sidebar is hidden (so the button never moves out from under the pointer's corner)
        let side_toggle = side_btn();
        let content_toggle = side_btn();
        split
            .bind_property("show-sidebar", &content_toggle, "visible")
            .invert_boolean()
            .sync_create()
            .build();
        // the sidebar header already draws the left title buttons (window icon, etc.): only draw them
        // here while the sidebar is hidden, or a layout like "icon:close" shows the icon twice
        let sync = {
            let (c, split) = (start_controls.clone(), split.clone());
            move || c.set_visible(!c.is_empty() && !split.shows_sidebar())
        };
        sync();
        split.connect_show_sidebar_notify({
            let sync = sync.clone();
            move |_| sync()
        });
        start_controls.connect_empty_notify(move |_| sync());
        hrow.append(&content_toggle);
        hrow.append(&back_btn);
        hrow.append(&fwd_btn);
        hrow.append(&up_btn);

        let app_menu = gio::Menu::new();
        let s = gio::Menu::new();
        s.append(Some("New Window"), Some("win.new-window"));
        s.append(Some("New Tab"), Some("win.new-tab"));
        app_menu.append_section(None, &s);
        let s = gio::Menu::new();
        s.append(Some("Preferences"), Some("win.preferences"));
        s.append(Some("Command Palette"), Some("win.palette"));
        s.append(Some("Search Syntax"), Some("win.syntax"));
        s.append(Some("About Kestrel"), Some("win.about"));
        app_menu.append_section(None, &s);
        // mirrors the sidebar toggle in the top-right corner
        ends.prepend(
            &gtk::ToggleButton::builder()
                .icon_name("sidebar-show-right-symbolic")
                .tooltip_text("Preview Pane (Alt+P)")
                .action_name("win.preview")
                .build(),
        );
        ends.prepend(
            &gtk::MenuButton::builder()
                .icon_name("open-menu-symbolic")
                .menu_model(&app_menu)
                .primary(true)
                .tooltip_text("Menu")
                .build(),
        );
        // one View menu instead of six buttons: a centred title needs the same width free on both sides
        let view_menu = gio::Menu::new();
        let v = gio::Menu::new();
        v.append(Some("Details"), Some("win.view::list"));
        v.append(Some("Grid"), Some("win.view::grid"));
        v.append(Some("Columns"), Some("win.view::columns"));
        view_menu.append_section(None, &v);
        let v = gio::Menu::new();
        v.append(Some("Dual Pane"), Some("win.dual"));
        v.append(Some("Preview Pane"), Some("win.preview"));
        v.append(Some("Show Hidden Files"), Some("win.show-hidden"));
        view_menu.append_section(None, &v);
        let v = gio::Menu::new();
        let g = gio::Menu::new();
        for (label, by) in [("Nothing", "none"), ("Type", "type"), ("Date Modified", "date"), ("Size", "size")] {
            g.append(Some(label), Some(&format!("win.group::{by}")));
        }
        v.append_submenu(Some("Group By"), &g);
        v.append(Some("Folders First"), Some("win.folders-first"));
        view_menu.append_section(None, &v);
        ends.prepend(&scope_w);

        // command bar, after Windows Explorer's Home ribbon (Alex's order), icons only with each name
        // (and shortcut) as its tooltip:
        //   New, Open | Undo, Redo | Pin, Cut, Copy, Paste ‖ Rename | Compress, Extract | Delete | View
        // Buttons follow their actions, so update_actions greys them out to suit the selection.
        // Select and Properties live at the start of each pane's location bar.
        let rows = [
            gtk::Box::builder().spacing(2).css_classes(["toolbar"]).build(),
            gtk::Box::builder().spacing(2).css_classes(["toolbar"]).build(),
        ];
        let menu = |items: &[(&str, &str)]| {
            let m = gio::Menu::new();
            for (label, action) in items {
                m.append(Some(label), Some(action));
            }
            m
        };
        // icons only: the tooltip is also the accessible name, so screen readers say "Cut (Ctrl+X)"
        let named = |w: &gtk::Widget, tip: &str| {
            w.set_tooltip_text(Some(tip));
            w.update_property(&[gtk::accessible::Property::Label(tip)]);
        };
        let sep = || gtk::Separator::new(gtk::Orientation::Vertical);
        let button = |icon: &str, action: &str, tip: &str| {
            let b = gtk::Button::builder().icon_name(icon).action_name(action).build();
            named(b.upcast_ref(), tip);
            b
        };
        let menu_btn = |icon: &str, tip: &str, m: &gio::Menu| {
            let b = gtk::MenuButton::builder().icon_name(icon).menu_model(m).always_show_arrow(true).build();
            named(b.upcast_ref(), tip);
            b
        };
        let split_btn = |icon: &str, action: &str, tip: &str, more: &str, m: &gio::Menu| {
            let b = adw::SplitButton::builder().icon_name(icon).action_name(action).dropdown_tooltip(more).menu_model(m).build();
            named(b.upcast_ref(), tip);
            b
        };
        // the unclear glyphs carry a name that a wide bar shows; the inner button keeps image-button
        // padding so the measured widths above still hold while the name is hidden
        let names: RefCell<Vec<gtk::Label>> = RefCell::default();
        // (set_child drops GTK's own image-button class, so it goes back on afterwards)
        let with_name = |outer: &gtk::Widget, inner: Option<gtk::Widget>, icon: &str, text: &str| {
            let b = gtk::Box::builder().spacing(6).build();
            b.append(&gtk::Image::from_icon_name(icon));
            let l = gtk::Label::builder().label(text).visible(false).build();
            b.append(&l);
            names.borrow_mut().push(l);
            outer.set_property("child", &b);
            inner.into_iter().for_each(|i| i.add_css_class("image-button"));
        };
        // contextual buttons are shown only while they apply
        let contextual = |w: &gtk::Widget| _ = w.bind_property("sensitive", w, "visible").sync_create().build();

        let r = &rows[0];
        r.append(&menu_btn("list-add-symbolic", "New", &new_menu()));
        r.append(&menu_btn(
            "document-open-symbolic",
            "Open",
            &menu(&[
                ("Open", "win.open"),
                ("Open With…", "win.open-with"),
                ("Set Default App…", "win.set-default-app"),
                ("Open in New Tab", "win.open-tab"),
                ("Open in Terminal", "win.terminal"),
            ]),
        ));
        r.append(&sep());
        r.append(&button("edit-undo-symbolic", "win.undo", "Undo (Ctrl+Z)"));
        r.append(&button("edit-redo-symbolic", "win.redo", "Redo (Ctrl+Shift+Z)"));
        r.append(&sep());
        let pin = button("view-pin-symbolic", "win.add-bookmark", "Pin to the sidebar (Ctrl+D)");
        with_name(pin.upcast_ref(), Some(pin.clone().upcast()), "view-pin-symbolic", "Pin");
        r.append(&pin);
        r.append(&button("edit-cut-symbolic", "win.cut", "Cut (Ctrl+X)"));
        r.append(&split_btn(
            "edit-copy-symbolic",
            "win.copy",
            "Copy (Ctrl+C)",
            "Copy options",
            &menu(&[("Copy", "win.copy"), ("Copy Path", "win.copy-path")]),
        ));
        r.append(&split_btn(
            "edit-paste-symbolic",
            "win.paste",
            "Paste (Ctrl+V)",
            "Paste options",
            &menu(&[("Paste", "win.paste"), ("Paste as Link", "win.paste-link")]),
        ));

        let r = &rows[1];
        r.append(&button("document-edit-symbolic", "win.rename", "Rename (F2)"));
        r.append(&sep());
        // Archive: Compress always; Extract while an archive is selected (Explorer's Extract tab)
        let compress = button("package-x-generic-symbolic", "win.compress", "Compress into a zip, 7z or tar…");
        with_name(compress.upcast_ref(), Some(compress.clone().upcast()), "package-x-generic-symbolic", "Compress");
        r.append(&compress);
        let extract = split_btn(
            "folder-download-symbolic",
            "win.extract",
            "Extract Here",
            "Extract options",
            &menu(&[("Extract Here", "win.extract"), ("Extract To…", "win.extract-to"), ("Browse Archive", "win.browse-archive")]),
        );
        with_name(extract.upcast_ref(), extract.first_child(), "folder-download-symbolic", "Extract");
        // a split button stays sensitive itself (only its inner button greys), so follow the action
        let e = extract.clone();
        window.connect_action_enabled_changed(Some("extract"), move |_, _, on| e.set_visible(on));
        r.append(&extract);
        r.append(&sep());
        // destructive, so on its own
        r.append(&split_btn(
            "user-trash-symbolic",
            "win.trash",
            "Move to Trash (Delete)",
            "Delete options",
            &menu(&[("Move to Trash", "win.trash"), ("Delete Permanently", "win.delete")]),
        ));
        for (icon, label, action) in [
            ("edit-undo-symbolic", "Restore", "win.restore"),
            ("user-trash-full-symbolic", "Empty Trash…", "win.empty-trash"),
        ] {
            let b = button(icon, action, label);
            contextual(b.upcast_ref());
            r.append(&b);
        }
        r.append(&sep());
        let view = menu_btn("view-grid-symbolic", "View", &view_menu);
        with_name(view.upcast_ref(), view.first_child(), "view-grid-symbolic", "View");
        r.append(&view);

        // one row when there's room (a maximised window), else two. The bin measures its own width,
        // so the sidebar and preview pane count too.
        let cmd = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["command-bar"]).build();
        let row_sep = gtk::Separator::builder().orientation(gtk::Orientation::Vertical).visible(false).build();
        cmd.append(&rows[0]);
        cmd.append(&row_sep);
        cmd.append(&rows[1]);
        // too wide for a small window: scrolls sideways (touchpad, wheel) instead of widening the window
        let cmd_scroll = gtk::ScrolledWindow::builder()
            .child(&cmd)
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .build();
        let cmd_bar = adw::BreakpointBin::builder().width_request(1).height_request(1).child(&cmd_scroll).build();
        // narrowest: two compact rows; wider, one row that grows (the last matching breakpoint wins)
        cmd.add_css_class("compact");
        for (width, size, with_names) in BAR_SIZES {
            let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse(&format!("min-width: {width}sp")).unwrap());
            let classes: Vec<&str> = ["command-bar", size].into_iter().filter(|c| !c.is_empty()).collect();
            bp.add_setter(&cmd, "css-classes", Some(&classes.to_value()));
            bp.add_setter(&cmd, "orientation", Some(&gtk::Orientation::Horizontal.to_value()));
            bp.add_setter(&row_sep, "visible", Some(&true.to_value()));
            // only one breakpoint applies at a time, so each one that shows names sets them again
            if with_names {
                for l in names.borrow().iter() {
                    bp.add_setter(l, "visible", Some(&true.to_value()));
                }
            }
            cmd_bar.add_breakpoint(bp);
        }
        hrow.append(&row);
        hrow.append(&ends);

        let main = adw::ToolbarView::new();
        main.add_top_bar(&header);
        main.add_top_bar(&cmd_bar);
        main.add_top_bar(&bar.chips);
        // file-operation progress: what's running, how far, time left, Cancel
        main.add_bottom_bar(&ops.bar);
        // the shell's `cd`s move the current tab
        let term_me = me.clone();
        let term = crate::term::Term::new(&content, move |dir| {
            if let Some(w) = term_me.upgrade() {
                w.navigate(gio::File::for_path(dir));
            }
        });
        main.set_content(Some(&term.paned));

        let side = adw::ToolbarView::new();
        let side_header = adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new("Kestrel", "")).build();
        side_header.pack_start(&side_toggle);
        side.add_top_bar(&side_header);
        side.set_content(Some(&sidebar.root));
        split.set_sidebar(Some(&side));
        split.set_content(Some(&main));
        split.set_sidebar_width_fraction(0.18);
        toasts.set_child(Some(&split));
        window.set_content(Some(&toasts));

        // narrow windows: sidebar becomes an overlay, then the scope picker moves into the search info row
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 1000sp").unwrap());
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(bp);
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 760sp").unwrap());
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        bp.add_setter(&scope_w, "visible", Some(&false.to_value()));
        bp.add_setter(&entry_w, "placeholder-text", Some(&"Search files…".to_value()));
        window.add_breakpoint(bp);

        Win {
            window,
            panes,
            active: Cell::new(0),
            ops,
            bar,
            back_btn,
            fwd_btn,
            up_btn,
            item_menu: item_menu.upcast(),
            bg_menu: bg_menu.upcast(),
            sidebar,
            preview,
            term,
            show_hidden: Cell::new(false),
            select_mode: Cell::new(false),
            me,
        }
    }

    pub fn current(&self) -> Option<Rc<Browser>> {
        let a = self.active.get();
        self.panes[a].current().or_else(|| self.panes[1 - a].current())
    }

    fn other(&self) -> Option<Rc<Browser>> {
        if !self.panes[1].root.is_visible() {
            return None;
        }
        self.panes[1 - self.active.get()].current()
    }

    pub fn navigate(&self, f: gio::File) {
        self.go(Loc::Dir(f));
    }

    pub fn go(&self, loc: Loc) {
        match self.current() {
            Some(b) => b.go(loc),
            None => {
                self.add_tab(self.active.get(), loc, true);
            }
        }
        if let Some(b) = self.current() {
            b.focus_view();
        }
    }

    pub fn add_tab(&self, pane: usize, loc: Loc, select: bool) -> Rc<Browser> {
        let b = Browser::new(self.ops.clone(), &self.item_menu, &self.bg_menu, loc);
        b.set_show_hidden(self.show_hidden.get());
        b.set_select_mode(self.select_mode.get());
        let s = crate::prefs::get();
        b.set_mode(s.view());
        b.set_scope(s.scope());
        // narrow window: the header's scope picker hides, so the search info row offers it
        self.bar.scope.bind_property("visible", &b.scope_slot, "visible").invert_boolean().sync_create().build();
        b.set_narrow(!self.bar.scope.get_visible());
        let w = Rc::downgrade(&b);
        self.bar.scope.connect_visible_notify(move |s| w.upgrade().into_iter().for_each(|b| b.set_narrow(!s.get_visible())));
        BROWSERS.with_borrow_mut(|v| v.push(b.clone()));
        let page = self.panes[pane].view.append(&b.root);
        crate::label_icon_buttons(b.root.upcast_ref());
        self.attach(&b, &page);
        if select {
            self.panes[pane].view.set_selected_page(&page);
        }
        b
    }

    /// Point a tab (new, or dragged in from elsewhere) at this window.
    fn attach(&self, b: &Rc<Browser>, page: &adw::TabPage) {
        *b.page.borrow_mut() = Some(page.clone());
        page.set_title(&b.title());
        let me = self.me.clone();
        let bw = Rc::downgrade(b);
        *b.on_change.borrow_mut() = Some(Rc::new(move || {
            if let (Some(w), Some(b)) = (me.upgrade(), bw.upgrade())
                && w.current().is_some_and(|c| Rc::ptr_eq(&c, &b))
            {
                w.update();
            }
        }));
        let me = self.me.clone();
        let bw = Rc::downgrade(b);
        *b.on_select.borrow_mut() = Some(Rc::new(move || {
            if let (Some(w), Some(b)) = (me.upgrade(), bw.upgrade())
                && w.current().is_some_and(|c| Rc::ptr_eq(&c, &b))
            {
                w.refresh_preview();
                w.update_actions();
            }
        }));
    }

    pub fn set_dual(&self, on: bool) {
        self.panes[1].root.set_visible(on);
        // side by side, the tab strips are what tell the two panes apart
        for p in &self.panes {
            p.bar.set_autohide(!on);
        }
        if on && self.panes[1].view.n_pages() == 0 {
            let loc = self.current().map_or_else(|| gio::File::for_path(glib::home_dir()), |b| b.base_dir());
            let keep = self.active.get();
            self.add_tab(1, Loc::Dir(loc), true);
            // stay in the pane you were in; the new one just opens beside it
            self.active.set(keep);
        }
        if !on && self.active.get() == 1 {
            self.set_active(0);
        }
        if let Some(a) = self.window.lookup_action("dual").and_downcast::<gio::SimpleAction>() {
            a.set_state(&on.to_variant());
        }
        for (i, p) in self.panes.iter().enumerate() {
            p.root.set_css_classes(if on && i != self.active.get() {
                &["pane", "inactive-pane"]
            } else {
                &["pane"]
            });
        }
    }

    fn set_active(&self, i: usize) {
        if self.active.replace(i) != i {
            self.set_dual(self.panes[1].root.is_visible());
            self.update();
        }
    }

    fn pane_emptied(&self, i: usize) {
        if i == 1 {
            self.set_dual(false);
        } else if self.panes[1].view.n_pages() > 0 && self.panes[1].root.is_visible() {
            while self.panes[1].view.n_pages() > 0 {
                let p = self.panes[1].view.nth_page(0);
                self.panes[1].view.transfer_page(&p, &self.panes[0].view, self.panes[0].view.n_pages());
            }
            self.set_dual(false);
        } else {
            self.window.close();
        }
    }

    /// Grey out menu items that don't apply to the current selection/location.
    fn update_actions(&self) {
        let b = self.current();
        // a look at the first few thousand is enough to know which commands apply
        let infos = b.as_ref().map(|b| b.selected_infos_first(2_000)).unwrap_or_default();
        let any = !infos.is_empty();
        let folder = infos.iter().any(|i| i.file_type() == gio::FileType::Directory);
        let archive = infos.iter().any(|i| {
            let n = i.name().to_string_lossy().to_lowercase();
            crate::archive::archive_ext(&n).is_some()
        });
        let trash = b.as_ref().is_some_and(|b| b.is_trash());
        let in_dir = b.as_ref().is_some_and(|b| b.dir().is_some()) && !trash;
        let columns = b.as_ref().is_some_and(|b| b.mode() == Mode::Columns && !b.is_searching());
        for (name, on) in [
            ("open", any),
            ("open-with", any),
            ("set-default-app", any),
            ("open-tab", folder),
            ("open-other", folder || in_dir),
            ("locate", any && b.as_ref().is_some_and(|b| b.is_searching())),
            ("cut", any),
            ("copy", any),
            ("copy-other", any),
            ("move-other", any),
            ("rename", any && !trash),
            ("trash", any && !trash),
            ("restore", any && trash),
            ("empty-trash", trash),
            ("delete", any),
            ("tag", any),
            ("compress", any),
            ("extract", archive),
            ("extract-to", archive),
            ("browse-archive", infos.iter().any(|i| crate::archive::browsable(&i.name().to_string_lossy()))),
            ("paste", in_dir),
            ("paste-link", in_dir),
            ("copy-to", any),
            ("move-to", any && !trash),
            ("new-folder-with", any && in_dir),
            ("select-same-type", any && !columns),
            ("select-matching", b.is_some() && !columns),
            ("new-folder", in_dir),
            ("new-doc", in_dir),
            ("new-shortcut-file", in_dir),
            ("new-shortcut-folder", in_dir),
        ] {
            if let Some(a) = self.window.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                a.set_enabled(on);
            }
        }
    }

    fn refresh_preview(&self) {
        if !self.preview.root.is_visible() {
            return;
        }
        let Some(b) = self.current() else { return };
        let infos = b.selected_infos();
        let git = match infos.as_slice() {
            [i] => crate::browser::info_file(i).and_then(|f| b.git_status(&f)),
            _ => None,
        };
        self.preview.show(&infos, git);
    }

    /// Reflect the current tab in the header.
    pub fn update(&self) {
        self.refresh_preview();
        self.update_actions();
        let Some(b) = self.current() else { return };
        self.term.follow(b.dir().and_then(|d| d.path()));
        self.back_btn.set_sensitive(b.can_back());
        self.fwd_btn.set_sensitive(b.can_forward());
        self.window.set_title(Some(&format!("{} — Kestrel", b.title())));
        if let Some(a) = self.window.lookup_action("view").and_downcast::<gio::SimpleAction>() {
            a.set_state(&b.mode().name().to_variant());
        }
        self.up_btn.set_sensitive(b.is_searching() || b.base_dir().parent().is_some());
        // the search box mirrors the active tab (tab switches, sidebar searches). The tab keeps the
        // query trimmed, so compare trimmed: rewriting "invoice " as "invoice" while you type ate the
        // space and threw the cursor back to the start.
        let q = b.query().unwrap_or_default();
        if self.bar.entry.text().trim() != q.trim() {
            self.set_entry(&q);
        }
        self.sync_chips();
        let si = Scope::ALL.iter().position(|s| *s == b.scope()).unwrap_or(0) as u32;
        if self.bar.scope.selected() != si {
            self.bar.setting.set(true);
            self.bar.scope.set_selected(si);
            self.bar.setting.set(false);
        }
    }

    /// Start the daemon through polkit, then retry the current search.
    pub(super) fn start_service(&self) {
        let me = self.me.clone();
        glib::spawn_future_local(async move {
            let ok = gio::spawn_blocking(|| {
                std::process::Command::new("pkexec")
                    .args(["systemctl", "start", "kestrel-indexd"])
                    .status()
                    .is_ok_and(|s| s.success())
            })
            .await
            .unwrap_or(false);
            let Some(w) = me.upgrade() else { return };
            if !ok {
                w.ops.toast("Couldn't start the search service");
                return;
            }
            // the first scan takes a few seconds before the socket appears
            for _ in 0..60 {
                if std::os::unix::net::UnixStream::connect(kestrel_index::proto::socket_path()).is_ok() {
                    if let Some(b) = w.current() {
                        b.reload();
                    }
                    return;
                }
                glib::timeout_future(std::time::Duration::from_millis(500)).await;
            }
            w.ops.toast("The search service started but isn't answering yet");
        });
    }

    pub fn save_session(&self) {
        let toks = |p: &Pane| p.browsers().iter().map(|b| b.loc().to_token()).collect();
        let s = Session {
            left: toks(&self.panes[0]),
            right: if self.panes[1].root.is_visible() { toks(&self.panes[1]) } else { vec![] },
            dual: self.panes[1].root.is_visible(),
            hidden: self.show_hidden.get(),
            mode: self.current().map_or("list", |b| b.mode().name()).into(),
            size: self.window.default_size(),
            preview: self.preview.root.is_visible(),
        };
        let p = session_file();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(p, serde_json::to_string_pretty(&s).unwrap());
    }

    fn act(&self, name: &str, f: impl Fn(&Rc<Win>) + 'static) {
        let a = gio::SimpleAction::new(name, None);
        let me = self.me.clone();
        a.connect_activate(move |_, _| {
            if let Some(w) = me.upgrade() {
                f(&w);
            }
        });
        self.window.add_action(&a);
    }

    /// Selected files of the current tab, or nothing.
    fn sel(&self) -> Vec<gio::File> {
        self.current().map(|b| b.selected_files()).unwrap_or_default()
    }

    /// Folder actions apply to: a single selected folder, else the current folder.
    fn target_dir(&self) -> Option<gio::File> {
        let b = self.current()?;
        let infos = b.selected_infos_first(2);
        match infos.as_slice() {
            [i] if i.file_type() == gio::FileType::Directory => crate::browser::info_file(i),
            _ => b.dir(),
        }
    }

    fn wire(self: &Rc<Self>) {
        for (i, p) in self.panes.iter().enumerate() {
            let me = self.me.clone();
            p.view.connect_selected_page_notify(move |_| {
                if let Some(w) = me.upgrade() {
                    w.set_active(i);
                    w.update();
                }
            });
            p.view.connect_close_page(|view, page| {
                unregister(&page.child());
                view.close_page_finish(page, true);
                glib::Propagation::Stop
            });
            let me = self.me.clone();
            p.view.connect_page_attached(move |_, page, _| {
                if let (Some(w), Some(b)) = (me.upgrade(), find(&page.child())) {
                    w.attach(&b, page);
                }
            });
            let me = self.me.clone();
            p.view.connect_page_detached(move |view, _, _| {
                if view.n_pages() == 0
                    && let Some(w) = me.upgrade()
                {
                    // let AdwTabView finish the detach before we move or close things
                    glib::idle_add_local_once(move || w.pane_emptied(i));
                }
            });
            let me = self.me.clone();
            p.view.connect_create_window(move |_| {
                let w = me.upgrade()?;
                let nw = Win::new(&w.window.application()?.downcast().ok()?, vec![], vec![], false);
                nw.window.present();
                Some(nw.panes[0].view.clone())
            });
            let fc = gtk::EventControllerFocus::new();
            let me = self.me.clone();
            fc.connect_enter(move |_| me.upgrade().into_iter().for_each(|w| w.set_active(i)));
            p.root.add_controller(fc);
            let g = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
            let me = self.me.clone();
            g.connect_pressed(move |_, _, _, _| me.upgrade().into_iter().for_each(|w| w.set_active(i)));
            p.root.add_controller(g);
        }

        // File keys. On the window in the bubble phase: text fields get Ctrl+C/V/Z, Delete, Backspace
        // first and stop them; everything else (including "focus nowhere" after navigating) lands here.
        let sc = gtk::ShortcutController::new();
        sc.set_propagation_phase(gtk::PropagationPhase::Bubble);
        for (key, action) in [
            ("Delete", "win.trash"),
            ("KP_Delete", "win.trash"),
            ("<Shift>Delete", "win.delete"),
            ("F2", "win.rename"),
            ("<Control>c", "win.copy"),
            ("<Control>x", "win.cut"),
            ("<Control>v", "win.paste"),
            ("<Control>z", "win.undo"),
            ("<Control><Shift>z", "win.redo"),
            ("<Control>y", "win.redo"),
            ("<Control>a", "win.select-all"),
            ("<Control><Shift>a", "win.select-none"),
            ("<Control><Shift>i", "win.invert-selection"),
            ("BackSpace", "win.up"),
            ("<Alt>Return", "win.properties"),
            ("<Control><Shift>c", "win.copy-path"),
            ("space", "win.preview"),
            ("Menu", "win.context-menu"),
            ("<Shift>F10", "win.context-menu"),
            ("Escape", "win.clear-search"),
        ] {
            sc.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string(key), Some(gtk::NamedAction::new(action))));
        }
        self.window.add_controller(sc);
        // the mouse's back/forward thumb buttons (8 and 9 on X11 and Wayland)
        let mouse = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
        let win = self.window.clone();
        mouse.connect_pressed(move |g, _, _, _| {
            let action = match g.current_button() {
                8 => "win.back",
                9 => "win.forward",
                _ => return,
            };
            g.set_state(gtk::EventSequenceState::Claimed);
            let _ = WidgetExt::activate_action(&win, action, None);
        });
        self.window.add_controller(mouse);

        // start typing anywhere (outside a text field) to search; also bubble phase, for the same reason
        let k = gtk::EventControllerKey::new();
        k.set_propagation_phase(gtk::PropagationPhase::Bubble);
        let me = self.me.clone();
        k.connect_key_pressed(move |_, key, _, mods| {
            let Some(w) = me.upgrade() else { return glib::Propagation::Proceed };
            if !crate::prefs::get().type_to_search {
                return glib::Propagation::Proceed;
            }
            let printable = key.to_unicode().filter(|c| !c.is_control() && *c != ' ');
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) || printable.is_none() {
                return glib::Propagation::Proceed;
            }
            w.focus_search(Some(&printable.unwrap().to_string()));
            glib::Propagation::Stop
        });
        self.window.add_controller(k);

        // search box
        let me = self.me.clone();
        // our own debounce on `changed`: GtkSearchEntry's delayed search-changed fires after the
        // `setting` guard is already reset, and didn't fire reliably while typing
        self.bar.entry.connect_changed(move |_| {
            let Some(w) = me.upgrade() else { return };
            w.show_suggestions();
            w.sync_chips();
            if w.bar.setting.get() {
                return;
            }
            if let Some(id) = w.bar.debounce.take() {
                id.remove();
            }
            let me = w.me.clone();
            // long enough that `.pdf` typed at speed arrives whole, not as `.` first
            *w.bar.debounce.borrow_mut() = Some(glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                if let Some(w) = me.upgrade() {
                    w.bar.debounce.take();
                    // a bare `.` or `*` matches everything; wait for more (Enter still runs it)
                    let t = w.bar.entry.text();
                    if !t.is_empty() && t.trim_matches(|c: char| c == '.' || c == '*' || c.is_whitespace()).is_empty() {
                        return;
                    }
                    w.on_search_changed();
                }
            }));
        });
        let me = self.me.clone();
        self.bar
            .entry
            .connect_activate(move |_| me.upgrade().into_iter().for_each(|w| w.commit_search()));
        // Esc: clear the search (back to the folder); Esc on an empty box: back to the file list
        let me = self.me.clone();
        self.bar.entry.connect_stop_search(move |e| {
            let Some(w) = me.upgrade() else { return };
            w.bar.history.popdown();
            if e.text().is_empty() {
                w.current().into_iter().for_each(|b| b.focus_view());
            } else {
                e.set_text("");
                w.current().into_iter().for_each(|b| b.clear_search());
            }
        });
        let k = gtk::EventControllerKey::new();
        let me = self.me.clone();
        k.connect_key_pressed(move |_, key, _, _| {
            let Some(w) = me.upgrade() else { return glib::Propagation::Proceed };
            if key == gdk::Key::Tab {
                let first = w.bar.suggestions.borrow().first().cloned();
                if let Some(full) = first {
                    w.take_suggestion(&full, false);
                    return glib::Propagation::Stop;
                }
            }
            if key == gdk::Key::Down
                && let Some(b) = w.current()
            {
                w.bar.history.popdown();
                b.focus_view();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        self.bar.entry.add_controller(k);
        let fc = gtk::EventControllerFocus::new();
        let me = self.me.clone();
        // recent searches on a click into the box (and on Ctrl+F / F6), not whenever it gets focus:
        // it's focused at launch, and the list popping up unasked covered the files
        let g = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let me2 = self.me.clone();
        g.connect_released(move |_, _, _, _| {
            let me = me2.clone();
            glib::idle_add_local_once(move || me.upgrade().into_iter().for_each(|w| w.show_suggestions()));
        });
        self.bar.entry.add_controller(g);
        fc.connect_leave(move |_| {
            // let a click on a history row land before hiding the list
            if let Some(w) = me.upgrade() {
                let h = w.bar.history.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || h.popdown());
            }
        });
        self.bar.entry.add_controller(fc);
        let me = self.me.clone();
        self.bar.scope.connect_selected_notify(move |d| {
            let Some(w) = me.upgrade() else { return };
            if w.bar.setting.get() {
                return;
            }
            if let Some(b) = w.current() {
                b.set_scope(Scope::ALL[d.selected().min(2) as usize]);
            }
        });

        let me = self.me.clone();
        self.window.connect_close_request(move |_| {
            if let Some(w) = me.upgrade() {
                w.save_session();
                for p in &w.panes {
                    for b in p.browsers() {
                        unregister(b.root.upcast_ref());
                    }
                }
                WINDOWS.with_borrow_mut(|v| v.retain(|x| !Rc::ptr_eq(x, &w)));
            }
            glib::Propagation::Proceed
        });

        self.actions();
        crate::label_icon_buttons(self.window.upcast_ref());
    }

    pub fn set_hidden(&self, on: bool) {
        if on != self.show_hidden.get() {
            let _ = WidgetExt::activate_action(&self.window, "win.show-hidden", None);
        }
    }
}

/// Search Syntax help: (group, [(example, meaning)]). Every example is a working query.
pub const SYNTAX: &[(&str, &[(&str, &str)])] = &[
    (
        "Combine words",
        &[
            ("invoice 2026", "Both words, in any order"),
            ("jpg|png", "Either word"),
            ("!draft", "Leave out names with this word"),
            ("\"tax return\"", "These words together, space included"),
        ],
    ),
    (
        "Match names",
        &[
            ("*.rs", "Wildcards match the whole name"),
            ("photos/2026", "A slash matches anywhere in the full path"),
            ("case:README", "Upper and lower case must match"),
            ("regex:^IMG_\\d+", "Regular expression"),
        ],
    ),
    (
        "Kind",
        &[
            ("file:", "Only files"),
            ("folder:", "Only folders"),
            ("ext:pdf;docx", "These extensions"),
            ("pic:", "Pictures. Also audio: video: doc: zip: exe: code: font:"),
            ("tag:red", "Tagged red, or tag:taxes once red is named Taxes (right-click a sidebar dot)"),
        ],
    ),
    (
        "Size",
        &[
            ("size:>1gb", "Bigger than 1 GB"),
            ("size:1mb..10mb", "Between two sizes"),
            ("size:empty", "Also tiny, small, medium, large, huge, gigantic"),
        ],
    ),
    (
        "Date modified",
        &[
            ("dm:today", "Also yesterday, thisweek, thismonth, thisyear"),
            ("dm:last7days", "The last 7 days. Also weeks, months, years"),
            ("dm:2026-10", "A year, month or day"),
            ("dm:>2026-10-01", "After a date"),
        ],
    ),
    (
        "Contents",
        &[
            ("content:invoice", "Text inside files (slower)"),
            ("dupe:", "Files that share a name with another file"),
            ("empty:", "Empty folders"),
        ],
    ),
];
