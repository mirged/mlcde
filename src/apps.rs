//! What the launcher offers (issue #17): applications from `.desktop`
//! files, the executables on `$PATH`, and how often each was launched.
//!
//! Both lists are cached and rebuilt only when one of their directories
//! changes (its mtime, or a file in it for `.desktop` files), so opening the
//! launcher doesn't stat thousands of files each time.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// Desktop file ID, e.g. `org.gnome.Nautilus.desktop`.
    pub id: String,
    pub name: String,
    pub generic: String,
    pub comment: String,
    pub keywords: Vec<String>,
    /// `Exec` with the field codes removed.
    pub exec: String,
    pub terminal: bool,
    pub icon: String,
}

/// The `[Desktop Entry]` group of a `.desktop` file, localised for `langs`
/// (most specific first, e.g. `["de_AT", "de"]`). None if it shouldn't be
/// shown: not an application, Hidden, NoDisplay, a failing TryExec, or
/// OnlyShowIn/NotShowIn excluding `desktops`.
pub fn parse_desktop(id: &str, text: &str, langs: &[String], desktops: &[String]) -> Option<App> {
    let mut in_entry = false;
    // key -> (rank of the locale matched: lower is better, value)
    let mut kv: HashMap<&str, (usize, String)> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        let (key, rank) = match k.split_once('[') {
            Some((key, loc)) => {
                let loc = loc.trim_end_matches(']');
                // drop the encoding and modifier for the comparison
                let base = loc.split(['.', '@']).next().unwrap_or(loc);
                match langs.iter().position(|l| l == base) {
                    Some(r) => (key, r),
                    None => continue,
                }
            }
            None => (k, usize::MAX),
        };
        if kv.get(key).is_none_or(|(r, _)| rank < *r) {
            kv.insert(key, (rank, unescape(v)));
        }
    }
    let get = |k: &str| kv.get(k).map(|(_, v)| v.as_str()).unwrap_or("");
    let yes = |k: &str| get(k).eq_ignore_ascii_case("true");
    if get("Type") != "Application" || yes("Hidden") || yes("NoDisplay") || get("Name").is_empty() {
        return None;
    }
    let list = |k: &str| get(k).split(';').filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>();
    let only = list("OnlyShowIn");
    if !only.is_empty() && !only.iter().any(|d| desktops.contains(d)) {
        return None;
    }
    if list("NotShowIn").iter().any(|d| desktops.contains(d)) {
        return None;
    }
    let try_exec = get("TryExec");
    if !try_exec.is_empty() && !is_executable(try_exec) {
        return None;
    }
    let exec = strip_field_codes(get("Exec"));
    if exec.is_empty() {
        return None;
    }
    Some(App {
        id: id.to_string(),
        name: get("Name").to_string(),
        generic: get("GenericName").to_string(),
        comment: get("Comment").to_string(),
        keywords: list("Keywords"),
        exec,
        terminal: yes("Terminal"),
        icon: get("Icon").to_string(),
    })
}

/// `\s \n \t \r \\` escapes of string values.
fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// Removes `%f %F %u %U %i %c %k` (and the deprecated ones); `%%` is `%`.
pub fn strip_field_codes(exec: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        // any other code is dropped
        if it.next() == Some('%') {
            out.push('%');
        }
    }
    // collapse the spaces the codes leave
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_executable(cmd: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let ok = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if cmd.contains('/') {
        return ok(Path::new(cmd));
    }
    std::env::var("PATH").unwrap_or_default().split(':').any(|d| ok(&Path::new(d).join(cmd)))
}

/// `LANG=de_AT.UTF-8` → `["de_AT", "de"]` (LC_ALL and LC_MESSAGES first).
pub fn langs() -> Vec<String> {
    let v = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    let base = v.split(['.', '@']).next().unwrap_or("");
    if base.is_empty() || base == "C" || base == "POSIX" {
        return vec![];
    }
    let mut out = vec![base.to_string()];
    if let Some((lang, _)) = base.split_once('_') {
        out.push(lang.to_string());
    }
    out
}

pub fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let data_home =
        std::env::var("XDG_DATA_HOME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| format!("{home}/.local/share"));
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(data_home.as_str())
        .chain(dirs.split(':'))
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join("applications"))
        .collect()
}

/// mtimes of the directories and files a scan depended on.
type Stamp = Vec<(PathBuf, Option<SystemTime>)>;

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn still_valid(stamp: &Stamp) -> bool {
    stamp.iter().all(|(p, t)| mtime(p) == *t)
}

/// All visible applications, the first directory winning for each ID,
/// sorted by name.
pub fn scan_apps(dirs: &[PathBuf], langs: &[String], desktops: &[String]) -> (Vec<App>, Stamp) {
    let mut stamp = vec![];
    let mut seen: HashMap<String, Option<App>> = HashMap::new();
    for dir in dirs {
        walk(
            dir,
            dir,
            &mut |id, path| {
                if seen.contains_key(&id) {
                    return;
                }
                let app = std::fs::read_to_string(path).ok().and_then(|t| parse_desktop(&id, &t, langs, desktops));
                // a hidden entry earlier in the path still hides later ones
                seen.insert(id, app);
            },
            &mut stamp,
        );
    }
    let mut apps: Vec<App> = seen.into_values().flatten().collect();
    apps.sort_by_cached_key(|a| (a.name.to_lowercase(), a.id.clone()));
    (apps, stamp)
}

/// Calls `f(id, path)` for each `.desktop` file under `dir`; subdirectory
/// names become part of the ID (`kde/foo.desktop` → `kde-foo.desktop`).
fn walk(root: &Path, dir: &Path, f: &mut dyn FnMut(String, &Path), stamp: &mut Stamp) {
    stamp.push((dir.to_path_buf(), mtime(dir)));
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        // Don't follow symlinks: a symlink cycle would recurse forever.
        let is_dir = p.symlink_metadata().map(|m| m.file_type().is_dir()).unwrap_or(false);
        if is_dir {
            walk(root, &p, f, stamp);
        } else if p.extension().is_some_and(|e| e == "desktop") {
            // files are edited in place (dir mtime unchanged): watch them too
            stamp.push((p.clone(), mtime(&p)));
            let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('/', "-");
            f(rel, &p);
        }
    }
}

pub fn scan_executables() -> (Vec<String>, Stamp) {
    use std::os::unix::fs::PermissionsExt;
    let mut out = BTreeSet::new();
    let mut stamp = vec![];
    for dir in std::env::var("PATH").unwrap_or_default().split(':').filter(|d| !d.is_empty()) {
        stamp.push((PathBuf::from(dir), mtime(Path::new(dir))));
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if md.is_file()
                && md.permissions().mode() & 0o111 != 0
                && let Some(n) = e.file_name().to_str()
            {
                out.insert(n.to_string());
            }
        }
    }
    (out.into_iter().collect(), stamp)
}

#[derive(Default)]
struct Cache {
    apps: Option<(Rc<Vec<App>>, Stamp, String)>,
    exes: Option<(Rc<Vec<String>>, Stamp, String)>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
}

/// Cached [`scan_apps`] over the XDG directories.
pub fn apps() -> Rc<Vec<App>> {
    let env = format!(
        "{:?}",
        ["XDG_DATA_HOME", "XDG_DATA_DIRS", "XDG_CURRENT_DESKTOP", "LANG", "LC_ALL", "LC_MESSAGES"].map(std::env::var)
    );
    CACHE.with_borrow_mut(|c| {
        if let Some((a, stamp, e)) = &c.apps
            && *e == env
            && still_valid(stamp)
        {
            return a.clone();
        }
        let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_else(|_| "mlcde".into())
            .split(':')
            .map(str::to_string)
            .collect();
        let t0 = std::time::Instant::now();
        let (a, stamp) = scan_apps(&application_dirs(), &langs(), &desktops);
        crate::log::debug!("apps", "{} applications in {:.1} ms", a.len(), t0.elapsed().as_secs_f64() * 1e3);
        let a = Rc::new(a);
        c.apps = Some((a.clone(), stamp, env));
        a
    })
}

/// Cached [`scan_executables`].
pub fn executables() -> Rc<Vec<String>> {
    let env = std::env::var("PATH").unwrap_or_default();
    CACHE.with_borrow_mut(|c| {
        if let Some((x, stamp, e)) = &c.exes
            && *e == env
            && still_valid(stamp)
        {
            return x.clone();
        }
        let (x, stamp) = scan_executables();
        let x = Rc::new(x);
        c.exes = Some((x.clone(), stamp, env));
        x
    })
}

// ----------------------------------------------------------------------
// Usage counts: ~/.local/state/mlcde/launcher-usage, "count<TAB>key" lines.

fn usage_path() -> PathBuf {
    crate::log::state_dir().join("launcher-usage")
}

pub fn usage() -> HashMap<String, u64> {
    let text = std::fs::read_to_string(usage_path()).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (n, k) = l.split_once('\t')?;
            Some((k.to_string(), n.parse().ok()?))
        })
        .collect()
}

/// Counts one use of `key`. Keeps the 500 most used.
pub fn count_use(key: &str) -> std::io::Result<()> {
    let mut u = usage();
    *u.entry(key.replace(['\n', '\t'], " ")).or_default() += 1;
    let mut v: Vec<(String, u64)> = u.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.truncate(500);
    let text: String = v.iter().map(|(k, n)| format!("{n}\t{k}\n")).collect();
    let p = usage_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIREFOX: &str = "[Desktop Entry]\nType=Application\nName=Firefox\nName[de]=Firefox-Browser\n\
        GenericName=Web Browser\nKeywords=web;internet;\nExec=firefox %u\nIcon=firefox\n\
        [Desktop Action new-window]\nName=New Window\nExec=firefox --new-window %u\n";

    fn de(text: &str) -> Option<App> {
        parse_desktop("x.desktop", text, &["de_AT".into(), "de".into()], &["mlcde".into()])
    }

    #[test]
    fn parses_and_localises() {
        let a = de(FIREFOX).unwrap();
        assert_eq!(a.name, "Firefox-Browser");
        assert_eq!(a.exec, "firefox"); // the action group doesn't override
        assert_eq!(a.generic, "Web Browser");
        assert_eq!(a.keywords, vec!["web", "internet"]);
        let a = parse_desktop("x", FIREFOX, &[], &[]).unwrap();
        assert_eq!(a.name, "Firefox");
    }

    #[test]
    fn hides_what_should_be_hidden() {
        let base = "[Desktop Entry]\nType=Application\nName=A\nExec=a\n";
        assert!(de(base).is_some());
        assert!(de(&format!("{base}NoDisplay=true\n")).is_none());
        assert!(de(&format!("{base}Hidden=true\n")).is_none());
        assert!(de(&format!("{base}TryExec=/nonexistent/bin\n")).is_none());
        assert!(de(&format!("{base}TryExec=sh\n")).is_some());
        assert!(de(&format!("{base}OnlyShowIn=GNOME;KDE;\n")).is_none());
        assert!(de(&format!("{base}OnlyShowIn=mlcde;\n")).is_some());
        assert!(de(&format!("{base}NotShowIn=mlcde;\n")).is_none());
        assert!(de("[Desktop Entry]\nType=Link\nName=A\nURL=x\n").is_none());
    }

    #[test]
    fn field_codes() {
        assert_eq!(strip_field_codes("foo %U --bar %f"), "foo --bar");
        assert_eq!(strip_field_codes("printf 100%%"), "printf 100%");
        assert_eq!(strip_field_codes("app --icon %i %c %k"), "app --icon");
    }

    #[test]
    fn earlier_dirs_win_and_subdirs_join_ids() {
        let root = std::env::temp_dir().join(format!("mlcde-apps-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(a.join("kde")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let entry = |n: &str| format!("[Desktop Entry]\nType=Application\nName={n}\nExec={n}\n");
        std::fs::write(a.join("one.desktop"), entry("One")).unwrap();
        std::fs::write(a.join("kde/two.desktop"), entry("Two")).unwrap();
        std::fs::write(b.join("one.desktop"), entry("Other")).unwrap();
        // hidden in the user's dir hides the system one
        std::fs::write(a.join("three.desktop"), "[Desktop Entry]\nType=Application\nName=T\nExec=t\nHidden=true\n")
            .unwrap();
        std::fs::write(b.join("three.desktop"), entry("Three")).unwrap();
        let (apps, stamp) = scan_apps(&[a.clone(), b], &[], &[]);
        let names: Vec<(&str, &str)> = apps.iter().map(|x| (x.id.as_str(), x.name.as_str())).collect();
        assert_eq!(names, vec![("one.desktop", "One"), ("kde-two.desktop", "Two")]);
        assert!(still_valid(&stamp));
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(a.join("one.desktop"), entry("Uno")).unwrap();
        assert!(!still_valid(&stamp));
        let _ = std::fs::remove_dir_all(root);
    }
}
