//! How a folder's entries are arranged: grouped under headings (by type, date or size) or not, and
//! folders ahead of files or mixed in. One choice for every tab, kept in Preferences.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GroupBy {
    #[default]
    None,
    Type,
    Date,
    Size,
}

impl GroupBy {
    pub fn name(self) -> &'static str {
        match self {
            GroupBy::None => "none",
            GroupBy::Type => "type",
            GroupBy::Date => "date",
            GroupBy::Size => "size",
        }
    }
    pub fn parse(s: &str) -> GroupBy {
        match s {
            "type" => GroupBy::Type,
            "date" => GroupBy::Date,
            "size" => GroupBy::Size,
            _ => GroupBy::None,
        }
    }
}

thread_local! {
    /// (group by, folders first): read by every tab's sorters.
    static LAYOUT: Cell<(GroupBy, bool)> = const { Cell::new((GroupBy::None, true)) };
    /// Local midnight today (unix time) and when it was worked out: sorting asks once per comparison.
    static MIDNIGHT: Cell<(i64, i64)> = const { Cell::new((0, 0)) };
}

pub fn layout() -> (GroupBy, bool) {
    LAYOUT.get()
}

pub fn set_layout(group: GroupBy, folders_first: bool) {
    LAYOUT.set((group, folders_first));
}

fn midnight() -> i64 {
    let now = glib::real_time() / 1_000_000;
    let (at, asked) = MIDNIGHT.get();
    if now - asked < 60 && asked != 0 {
        return at;
    }
    let at = glib::DateTime::now_local()
        .ok()
        .and_then(|n| glib::DateTime::from_local(n.year(), n.month(), n.day_of_month(), 0, 0, 0.0).ok())
        .map_or(now - now % 86_400, |d| d.to_unix());
    MIDNIGHT.set((at, now));
    at
}

const DATES: [&str; 6] = ["Today", "Yesterday", "Earlier this week", "Earlier this month", "Earlier this year", "Long ago"];

/// Which DATES heading a time falls under, newest first. `midnight` is the start of today.
pub(crate) fn date_bucket(mtime: i64, midnight: i64) -> u8 {
    const DAY: i64 = 86_400;
    match midnight - mtime {
        d if d <= 0 => 0,
        d if d <= DAY => 1,
        d if d <= 6 * DAY => 2,
        d if d <= 30 * DAY => 3,
        d if d <= 365 * DAY => 4,
        _ => 5,
    }
}

const SIZES: [&str; 6] = ["Folders", "Huge (over 1 GB)", "Large (100 MB to 1 GB)", "Medium (1 to 100 MB)", "Small (under 1 MB)", "Empty"];

/// Which SIZES heading a file falls under, biggest first (folders have their own, on top).
pub(crate) fn size_bucket(bytes: u64) -> u8 {
    const MB: u64 = 1_000_000;
    match bytes {
        0 => 5,
        b if b < MB => 4,
        b if b < 100 * MB => 3,
        b if b < 1000 * MB => 2,
        _ => 1,
    }
}

/// Where an entry's group sorts, and the heading over it.
pub(crate) fn group_of(info: &gio::FileInfo, g: GroupBy) -> (u8, String) {
    match g {
        GroupBy::None => (0, String::new()),
        // folders lead; the other types run alphabetically
        GroupBy::Type if is_dirlike(info) => (0, "Folder".into()),
        GroupBy::Type => (1, keys(info).kind(info).to_string()),
        GroupBy::Date => {
            let b = date_bucket(mtime(info), midnight());
            (b, DATES[b as usize].into())
        }
        GroupBy::Size => {
            let b = if is_dirlike(info) { 0 } else { size_bucket(info.size().max(0) as u64) };
            (b, SIZES[b as usize].into())
        }
    }
}

impl Browser {
    /// The grouping or folders-first choice changed: re-sort, and show or drop the headings.
    pub fn regroup(&self) {
        let (g, _) = layout();
        self.dirs_first.changed(gtk::SorterChange::Different);
        if g == GroupBy::None {
            self.sorted.set_section_sorter(None::<&gtk::Sorter>);
            self.list.set_header_factory(None::<&gtk::ListItemFactory>);
            return;
        }
        // by type: compare the cached labels in place (group_of would copy both for each comparison)
        fn by_type(i: &gio::FileInfo) -> (u8, &str) {
            if is_dirlike(i) { (0, "") } else { (1, keys(i).kind(i)) }
        }
        self.sorted.set_section_sorter(Some(&gtk::CustomSorter::new(move |a, b| match g {
            GroupBy::Type => cmp(by_type(info_of(a)), by_type(info_of(b))),
            _ => cmp(group_of(info_of(a), g).0, group_of(info_of(b), g).0),
        })));
        let f = gtk::SignalListItemFactory::new();
        f.connect_setup(|_, h| {
            let l = gtk::Label::builder().xalign(0.0).css_classes(["heading", "group-heading"]).build();
            h.downcast_ref::<gtk::ListHeader>().unwrap().set_child(Some(&l));
        });
        f.connect_bind(move |_, h| {
            let h = h.downcast_ref::<gtk::ListHeader>().unwrap();
            let (Some(l), Some(info)) = (h.child().and_downcast::<gtk::Label>(), h.item().and_downcast::<gio::FileInfo>()) else {
                return;
            };
            let n = h.n_items();
            l.set_text(&format!("{}  ·  {}", group_of(&info, g).1, thousands(n as u64)));
        });
        self.list.set_header_factory(Some(&f));
    }
}

/// `*.jpg`, `IMG_????.*`, `report`: `*` any run, `?` any one character, case ignored. A pattern
/// with neither matches names containing it. Several patterns: separate with spaces or commas.
pub(crate) fn name_matches(patterns: &str, name: &str) -> bool {
    let name: Vec<char> = name.to_lowercase().chars().collect();
    patterns
        .split([',', ' '])
        .filter(|p| !p.is_empty())
        .any(|p| {
            let p = p.to_lowercase();
            let pat: Vec<char> = if p.contains(['*', '?']) { p.chars().collect() } else { format!("*{p}*").chars().collect() };
            glob(&pat, &name)
        })
}

fn glob(pat: &[char], s: &[char]) -> bool {
    // the usual two-pointer match, backtracking to the last `*`
    let (mut p, mut i, mut star, mut mark) = (0, 0, None, 0);
    while i < s.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == s[i]) {
            p += 1;
            i += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some(p);
            mark = i;
            p += 1;
        } else if let Some(sp) = star {
            p = sp + 1;
            mark += 1;
            i = mark;
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert!(name_matches("*.jpg", "Holiday.JPG"));
        assert!(!name_matches("*.jpg", "holiday.jpeg"));
        assert!(name_matches("*.jpg, *.png", "a.png"));
        assert!(name_matches("IMG_????.*", "IMG_0001.txt"));
        assert!(!name_matches("IMG_????.*", "IMG_001.txt"));
        assert!(name_matches("report", "Q3 Report final.pdf"));
        assert!(name_matches("a*b*c", "aXXbYYc"));
        assert!(!name_matches("a*b*c", "aXXbYY"));
        assert!(name_matches("*", ""));
        assert!(!name_matches("", "anything"));
    }

    #[test]
    fn buckets() {
        let m = 1_000_000_000;
        assert_eq!(date_bucket(m + 5, m), 0);
        assert_eq!(date_bucket(m - 3600, m), 1);
        assert_eq!(date_bucket(m - 3 * 86_400, m), 2);
        assert_eq!(date_bucket(m - 20 * 86_400, m), 3);
        assert_eq!(date_bucket(m - 200 * 86_400, m), 4);
        assert_eq!(date_bucket(m - 900 * 86_400, m), 5);
        assert_eq!(size_bucket(0), 5);
        assert_eq!(size_bucket(999_999), 4);
        assert_eq!(size_bucket(5_000_000), 3);
        assert_eq!(size_bucket(500_000_000), 2);
        assert_eq!(size_bucket(5_000_000_000), 1);
    }
}
