//! Graphical catalog and CLI use the same Buildroot Opkg installation.
use anyhow::{Context, Result, bail, ensure};
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Font, FrameType},
    frame::Frame,
    prelude::*,
    window::Window,
};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
};

const FEED_PATH: &str = "/usr/share/folio/packages";
const CUSTOM_IPK_DIRS: &[&str] = &[
    "/mnt/kindle-books",
    "/mnt/kindle-books/packages",
    "/mnt/kindle-notes",
    "/mnt/kindle-downloads",
];
const PACKAGES_PER_PAGE: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
enum PackageSource {
    Catalog,
    LocalFile(PathBuf),
    InstalledOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PackageEntry {
    id: String,
    title: String,
    version: String,
    description: String,
    source: PackageSource,
}

impl PackageEntry {
    fn key(&self) -> String {
        match &self.source {
            PackageSource::LocalFile(path) => path.to_string_lossy().into_owned(),
            PackageSource::Catalog | PackageSource::InstalledOnly => self.id.clone(),
        }
    }

    fn display_title(&self) -> String {
        match &self.source {
            PackageSource::LocalFile(_) => format!("{} (Local .ipk)", self.title),
            PackageSource::Catalog | PackageSource::InstalledOnly => self.title.clone(),
        }
    }

    fn next_action(&self, installed: &str) -> Action {
        let present = is_installed(installed, &self.id);
        match &self.source {
            PackageSource::Catalog => {
                if present {
                    Action::Remove
                } else {
                    Action::Install
                }
            }
            PackageSource::LocalFile(_) => {
                if present {
                    Action::Replace
                } else {
                    Action::Install
                }
            }
            PackageSource::InstalledOnly => Action::Remove,
        }
    }

    fn subtitle(&self, installed: &str) -> String {
        match &self.source {
            PackageSource::LocalFile(path) => {
                let short_path = short_local_path(path);
                if let Some(cur) = installed_version(installed, &self.id) {
                    if !self.version.is_empty() && !cur.is_empty() {
                        format!("v{} replaces v{cur}  /  {short_path}", self.version)
                    } else if !cur.is_empty() {
                        format!("Replaces v{cur}  /  {short_path}")
                    } else {
                        format!("Replaces installed  /  {short_path}")
                    }
                } else if !self.version.is_empty() {
                    format!("v{}  /  {short_path}", self.version)
                } else {
                    format!("Local .ipk  /  {short_path}")
                }
            }
            PackageSource::Catalog => {
                let installed_note = installed_version(installed, &self.id)
                    .filter(|cur| {
                        !cur.is_empty() && !self.version.is_empty() && *cur != self.version
                    })
                    .map(|cur| format!(" (installed v{cur})"))
                    .unwrap_or_default();
                if self.version.is_empty() {
                    self.description.clone()
                } else {
                    format!("v{}{installed_note}  /  {}", self.version, self.description)
                }
            }
            PackageSource::InstalledOnly => {
                if self.version.is_empty() {
                    self.description.clone()
                } else {
                    format!("v{}  /  {}", self.version, self.description)
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Install,
    Reinstall,
    Replace,
    Remove,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Install => "Install",
            Self::Reinstall => "Reinstall",
            Self::Replace => "Replace",
            Self::Remove => "Remove",
        }
    }

    fn progress_verb(self) -> &'static str {
        match self {
            Self::Install => "Installing",
            Self::Reinstall => "Reinstalling",
            Self::Replace => "Replacing",
            Self::Remove => "Removing",
        }
    }

    fn done_verb(self) -> &'static str {
        match self {
            Self::Install => "Installed",
            Self::Reinstall => "Reinstalled",
            Self::Replace => "Replaced",
            Self::Remove => "Removed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InstallSpec {
    Catalog(String),
    LocalIpk(PathBuf),
}

#[derive(Clone)]
enum Msg {
    Run {
        key: String,
        id: String,
        display_name: String,
        source: PackageSource,
        action: Action,
    },
    Rescan,
    Page(usize),
    Done {
        display_name: String,
        action: Action,
        result: Result<String, String>,
    },
}

fn valid_package_id(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn has_ipk_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ipk"))
}

fn short_local_path(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    match path.parent().and_then(Path::file_name) {
        Some(dir) => format!("{}/{name}", dir.to_string_lossy()),
        None => name,
    }
}

fn default_metadata(id: &str) -> (String, String) {
    match id {
        "folio-browser" => (
            "Browser".into(),
            "Sandboxed touch web browser (NetSurf 3.11)".into(),
        ),
        "folio-clock" => ("Clock".into(), "Desk clock and reading timer".into()),
        "folio-files" => ("Files".into(), "Touch file manager and viewer".into()),
        "folio-notes" => ("Notes".into(), "Markdown and text notebook".into()),
        "folio-opds" => ("OPDS Catalog".into(), "Wireless OPDS book catalog".into()),
        "folio-reader" => ("Reader".into(), "E-book, CBZ and PDF reader".into()),
        "folio-sketch" => ("Sketch".into(), "Fast e-ink touch whiteboard".into()),
        "nano" => ("Nano".into(), "Text editor for the terminal".into()),
        "lua" => ("Lua".into(), "Interactive language and compiler".into()),
        "pv" => (
            "Pipe Viewer".into(),
            "Transfer speed and progress in the shell".into(),
        ),
        other => {
            let mut chars = other.chars();
            let title = match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            };
            (title, "Offline Buildroot package".into())
        }
    }
}

fn parse_installed_packages(installed: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in installed.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(id) = parts.next().filter(|s| valid_package_id(s)) else {
            continue;
        };
        let version = match parts.next() {
            Some("-") => parts.next().unwrap_or_default(),
            Some(ver) => ver,
            None => "",
        };
        out.push((id.to_string(), version.to_string()));
    }
    out
}

fn installed_version<'a>(installed: &'a str, id: &str) -> Option<&'a str> {
    installed.lines().find_map(|line| {
        let trimmed = line.trim();
        let mut parts = trimmed.split_whitespace();
        let pkg = parts.next()?;
        if pkg != id {
            return None;
        }
        match parts.next() {
            Some("-") => Some(parts.next().unwrap_or("")),
            Some(ver) => Some(ver),
            None => Some(""),
        }
    })
}

fn is_installed(installed: &str, id: &str) -> bool {
    installed_version(installed, id).is_some()
}

fn parse_catalog(raw: &str) -> HashMap<String, (String, String)> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(3, '|');
        let Some(id) = parts.next().map(str::trim).filter(|s| valid_package_id(s)) else {
            continue;
        };
        let version = parts.next().map(str::trim).unwrap_or_default().to_string();
        let desc = parts.next().map(str::trim).unwrap_or_default().to_string();
        map.insert(id.to_string(), (version, desc));
    }
    map
}

fn infer_ipk_identity(stem: &str) -> Option<(String, String)> {
    let mut parts = stem.split('_');
    if let (Some(name), Some(ver)) = (parts.next(), parts.next())
        && valid_package_id(name)
        && ver.as_bytes().first().is_some_and(u8::is_ascii_digit)
    {
        return Some((name.to_string(), ver.to_string()));
    }
    valid_package_id(stem).then(|| (stem.to_string(), String::new()))
}

fn discover_packages_in(feed: &Path) -> Vec<PackageEntry> {
    let catalog = fs::read_to_string(feed.join("CATALOG"))
        .map(|raw| parse_catalog(&raw))
        .unwrap_or_default();
    let Ok(entries) = fs::read_dir(feed) else {
        return Vec::new();
    };
    let mut packages = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !has_ipk_extension(&path) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !valid_package_id(stem) {
            continue;
        }
        let (default_title, default_desc) = default_metadata(stem);
        let (version, description) = match catalog.get(stem) {
            Some((v, d)) => (
                v.clone(),
                if d.is_empty() {
                    default_desc
                } else {
                    d.clone()
                },
            ),
            None => (String::new(), default_desc),
        };
        packages.push(PackageEntry {
            id: stem.to_string(),
            title: default_title,
            version,
            description,
            source: PackageSource::Catalog,
        });
    }
    packages.sort_by(|a, b| a.id.cmp(&b.id));
    packages
}

fn discover_custom_ipks_in(dirs: &[&Path]) -> Vec<PackageEntry> {
    let mut seen = HashSet::new();
    let mut packages = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || !has_ipk_extension(&path) {
                continue;
            }
            let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen.insert(canonical) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some((id, version)) = infer_ipk_identity(stem) else {
                continue;
            };
            let (title, description) = default_metadata(&id);
            packages.push(PackageEntry {
                id,
                title,
                version,
                description,
                source: PackageSource::LocalFile(path),
            });
        }
    }
    packages.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.key().cmp(&b.key())));
    packages
}

fn discover_all_in(feed: &Path, custom_dirs: &[&Path], installed: &str) -> Vec<PackageEntry> {
    let mut out = discover_custom_ipks_in(custom_dirs);
    let catalog = discover_packages_in(feed);
    let catalog_ids: HashSet<String> = catalog.iter().map(|p| p.id.clone()).collect();
    out.extend(catalog);
    let mut extra = Vec::new();
    for (id, version) in parse_installed_packages(installed) {
        if catalog_ids.contains(&id) {
            continue;
        }
        let (title, _) = default_metadata(&id);
        extra.push(PackageEntry {
            id,
            title,
            version,
            description: "Custom installed package".into(),
            source: PackageSource::InstalledOnly,
        });
    }
    extra.sort_by(|a, b| a.id.cmp(&b.id));
    out.extend(extra);
    out
}

fn discover_all(feed: &Path, installed: &str) -> Vec<PackageEntry> {
    let dirs: Vec<&Path> = CUSTOM_IPK_DIRS.iter().map(Path::new).collect();
    discover_all_in(feed, &dirs, installed)
}

fn is_ipk_path_spec(spec: &str) -> bool {
    spec.contains(['/', '\\']) || has_ipk_extension(Path::new(spec))
}

fn parse_install_spec(spec: &str) -> Result<InstallSpec> {
    if is_ipk_path_spec(spec) {
        let path = Path::new(spec);
        ensure!(has_ipk_extension(path), "Expected a .ipk package file");
        ensure!(path.is_file(), "Package file not found: {spec}");
        let canonical = fs::canonicalize(path)
            .with_context(|| format!("Failed to resolve package path: {spec}"))?;
        let text = canonical.to_str().context("Invalid package path")?;
        ensure!(!text.starts_with('-'), "Invalid package path");
        Ok(InstallSpec::LocalIpk(canonical))
    } else {
        ensure!(valid_package_id(spec), "Not in catalog");
        Ok(InstallSpec::Catalog(spec.to_string()))
    }
}

fn opkg_install_args(file: &str, force_replace: bool) -> Vec<String> {
    if force_replace {
        vec![
            "--force-reinstall".into(),
            "--force-downgrade".into(),
            "install".into(),
            file.into(),
        ]
    } else {
        vec!["install".into(), file.into()]
    }
}

fn system_feed() -> Result<PathBuf> {
    // Only the built-in system catalog may supply verified catalog packages.
    folio_core::data_dirs()
        .into_iter()
        .map(|p| p.join("folio/packages"))
        .find(|p| p == Path::new(FEED_PATH))
        .context("Missing system data path")
}

fn opkg(args: &[&str]) -> Result<String> {
    let out = Command::new("opkg")
        .args(["-f", "/etc/opkg/tablet.conf"])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn verify_catalog_checksums(feed: &Path) -> Result<()> {
    ensure!(
        Command::new("sha256sum")
            .current_dir(feed)
            .args(["-c", "SHA256SUMS"])
            .output()?
            .status
            .success(),
        "Package check failed"
    );
    Ok(())
}

fn install_catalog(name: &str, force_reinstall: bool) -> Result<String> {
    ensure!(valid_package_id(name), "Not in catalog");
    let feed = system_feed()?;
    let packages = discover_packages_in(&feed);
    ensure!(packages.iter().any(|p| p.id == name), "Not in catalog");
    verify_catalog_checksums(&feed)?;
    let force = force_reinstall
        || opkg(&["list-installed"])
            .map(|list| is_installed(&list, name))
            .unwrap_or(false);
    let file = feed.join(format!("{name}.ipk"));
    let file_str = file.to_str().context("Invalid catalog path")?;
    let owned = opkg_install_args(file_str, force);
    let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
    opkg(&refs)
}

fn install_local_ipk(path: &Path) -> Result<String> {
    ensure!(has_ipk_extension(path), "Expected a .ipk package file");
    ensure!(path.is_file(), "Package file not found");
    let canonical = fs::canonicalize(path).context("Failed to resolve package path")?;
    let file_str = canonical.to_str().context("Invalid package path")?;
    ensure!(!file_str.starts_with('-'), "Invalid package path");
    let owned = opkg_install_args(file_str, true);
    let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
    opkg(&refs)
}

fn remove_package(name: &str) -> Result<String> {
    ensure!(valid_package_id(name), "Invalid package name");
    let feed = system_feed()?;
    let in_catalog = discover_packages_in(&feed).iter().any(|p| p.id == name);
    let installed = opkg(&["list-installed"]).unwrap_or_default();
    ensure!(
        in_catalog || is_installed(&installed, name),
        "Package not installed"
    );
    opkg(&["remove", name])
}

fn run_cli_install(spec: &str, force_reinstall: bool) -> Result<String> {
    match parse_install_spec(spec)? {
        InstallSpec::Catalog(name) => install_catalog(&name, force_reinstall),
        InstallSpec::LocalIpk(path) => install_local_ipk(&path),
    }
}

fn run_entry_action(id: &str, source: &PackageSource, action: Action) -> Result<String> {
    match source {
        PackageSource::LocalFile(path) => install_local_ipk(path),
        PackageSource::Catalog => match action {
            Action::Install => install_catalog(id, false),
            Action::Reinstall | Action::Replace => install_catalog(id, true),
            Action::Remove => remove_package(id),
        },
        PackageSource::InstalledOnly => remove_package(id),
    }
}

fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    if bold {
        f.set_label_font(Font::HelveticaBold);
    }
    f.set_align(Align::Inside | Align::Left | Align::Wrap | Align::Clip);
}

fn action_button(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, active: bool) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(text);
    b.set_label_size(size);
    b.set_frame(FrameType::BorderBox);
    if active {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
    }
    b.clear_visible_focus();
    b
}

fn paint(
    w: &mut Window,
    packages: &[PackageEntry],
    installed: &str,
    page: usize,
    busy: Option<&str>,
    status: &str,
    s: app::Sender<Msg>,
) {
    w.clear();
    w.begin();
    label(42, 20, 350, 80, "Packages", 46, true);
    let mut rescan = action_button(404, 24, 142, 72, "Rescan", 22, false);
    if busy.is_none() {
        rescan.emit(s, Msg::Rescan);
    }
    action_button(559, 24, 155, 72, "Done", 22, false).set_callback(|_| app::quit());

    let local_count = packages
        .iter()
        .filter(|p| matches!(p.source, PackageSource::LocalFile(_)))
        .count();
    let catalog_count = packages
        .iter()
        .filter(|p| matches!(p.source, PackageSource::Catalog))
        .count();
    let subtitle = if packages.is_empty() {
        "Offline catalog    /    No packages found".into()
    } else if local_count > 0 {
        format!("{catalog_count} catalog    /    {local_count} local .ipk    /    Buildroot + Opkg")
    } else {
        format!(
            "Offline catalog    /    {} available    /    Buildroot + Opkg",
            packages.len()
        )
    };
    label(42, 110, 678, 38, &subtitle, 21, false);

    let start = page * PACKAGES_PER_PAGE;
    for (i, pkg) in packages
        .iter()
        .skip(start)
        .take(PACKAGES_PER_PAGE)
        .enumerate()
    {
        let y = 162 + i as i32 * 114;
        let row_key = pkg.key();
        let next = pkg.next_action(installed);
        let is_busy = busy == Some(row_key.as_str());
        let two_buttons =
            !is_busy && matches!(pkg.source, PackageSource::Catalog) && next == Action::Remove;
        let text_w = if two_buttons { 388 } else { 466 };
        let title_size = if two_buttons || matches!(pkg.source, PackageSource::LocalFile(_)) {
            26
        } else {
            28
        };
        let sub_size = if two_buttons || matches!(pkg.source, PackageSource::LocalFile(_)) {
            19
        } else {
            20
        };
        let title = pkg.display_title();
        label(42, y, text_w, 40, &title, title_size, true);
        label(
            42,
            y + 40,
            text_w,
            56,
            &pkg.subtitle(installed),
            sub_size,
            false,
        );

        if is_busy {
            action_button(524, y + 12, 189, 68, "Working…", 22, true);
        } else if two_buttons {
            let mut reinstall = action_button(442, y + 12, 132, 68, "Reinstall", 20, false);
            let mut remove = action_button(584, y + 12, 129, 68, "Remove", 20, false);
            if busy.is_none() {
                reinstall.emit(
                    s,
                    Msg::Run {
                        key: row_key.clone(),
                        id: pkg.id.clone(),
                        display_name: pkg.title.clone(),
                        source: pkg.source.clone(),
                        action: Action::Reinstall,
                    },
                );
                remove.emit(
                    s,
                    Msg::Run {
                        key: row_key,
                        id: pkg.id.clone(),
                        display_name: pkg.title.clone(),
                        source: pkg.source.clone(),
                        action: Action::Remove,
                    },
                );
            }
        } else {
            let active = matches!(next, Action::Install | Action::Replace);
            let mut b = action_button(524, y + 12, 189, 68, next.label(), 22, active);
            if busy.is_none() {
                b.emit(
                    s,
                    Msg::Run {
                        key: row_key,
                        id: pkg.id.clone(),
                        display_name: pkg.title.clone(),
                        source: pkg.source.clone(),
                        action: next,
                    },
                );
            }
        }
    }

    let pages = packages.len().div_ceil(PACKAGES_PER_PAGE).max(1);
    if pages > 1 {
        if page > 0 {
            action_button(42, 742, 180, 64, "Previous", 22, false).emit(s, Msg::Page(page - 1));
        }
        let mut pg = Frame::new(250, 742, 258, 64, None);
        pg.set_label(&format!("Page {}  /  {pages}", page + 1));
        pg.set_label_size(22);
        pg.set_label_font(Font::HelveticaBold);
        if page + 1 < pages {
            action_button(533, 742, 180, 64, "Next", 22, false).emit(s, Msg::Page(page + 1));
        }
    }

    let footer = if !status.is_empty() {
        status
    } else {
        "Drop custom .ipk files in Books, Notes or Downloads to install apps."
    };
    label(42, 814, 675, 64, footer, 20, !status.is_empty());

    w.end();
    w.redraw();
}

fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [a] if a == "list" => {
            print!("{}", opkg(&["list-installed"])?);
            return Ok(());
        }
        [a, target] => {
            let output = match a.as_str() {
                "install" => run_cli_install(target, false)?,
                "reinstall" => run_cli_install(target, true)?,
                "remove" => remove_package(target)?,
                _ => bail!("Expected install, reinstall, or remove"),
            };
            print!("{output}");
            return Ok(());
        }
        [] => (),
        _ => bail!("folio-packages [list|install NAME|PATH.ipk|reinstall NAME|remove NAME]"),
    };

    let feed = system_feed()?;
    let mut installed = opkg(&["list-installed"])?;
    let mut packages = discover_all(&feed, &installed);

    let application = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Msg>();
    let mut w = Window::new(0, 0, 758, 888, "Packages");
    w.set_xclass("org.folio.packages");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();
    w.show();

    let mut page = 0usize;
    let mut busy: Option<String> = None;
    let mut status = String::new();
    paint(
        &mut w,
        &packages,
        &installed,
        page,
        busy.as_deref(),
        &status,
        s,
    );

    while application.wait() {
        if let Some(msg) = r.recv() {
            match msg {
                Msg::Page(next_page) => {
                    if busy.is_none() {
                        page = next_page;
                        paint(
                            &mut w,
                            &packages,
                            &installed,
                            page,
                            busy.as_deref(),
                            &status,
                            s,
                        );
                    }
                }
                Msg::Rescan => {
                    if busy.is_none() {
                        if let Ok(updated) = opkg(&["list-installed"]) {
                            installed = updated;
                        }
                        packages = discover_all(&feed, &installed);
                        let pages = packages.len().div_ceil(PACKAGES_PER_PAGE).max(1);
                        page = page.min(pages - 1);
                        status = "Rescanned catalog and local .ipk packages.".into();
                        paint(
                            &mut w,
                            &packages,
                            &installed,
                            page,
                            busy.as_deref(),
                            &status,
                            s,
                        );
                    }
                }
                Msg::Run {
                    key,
                    id,
                    display_name,
                    source,
                    action,
                } => {
                    if busy.is_some() {
                        continue;
                    }
                    status = format!("{} {display_name}…", action.progress_verb());
                    busy = Some(key);
                    paint(
                        &mut w,
                        &packages,
                        &installed,
                        page,
                        busy.as_deref(),
                        &status,
                        s,
                    );
                    thread::spawn(move || {
                        let result =
                            run_entry_action(&id, &source, action).map_err(|e| e.to_string());
                        s.send(Msg::Done {
                            display_name,
                            action,
                            result,
                        });
                    });
                }
                Msg::Done {
                    display_name,
                    action,
                    result,
                } => {
                    busy = None;
                    match result {
                        Ok(_) => {
                            if let Ok(updated) = opkg(&["list-installed"]) {
                                installed = updated;
                            }
                            packages = discover_all(&feed, &installed);
                            let pages = packages.len().div_ceil(PACKAGES_PER_PAGE).max(1);
                            page = page.min(pages - 1);
                            status = format!("{} {display_name}.", action.done_verb());
                        }
                        Err(e) => {
                            status = format!("Failed ({display_name}): {e}");
                        }
                    }
                    paint(
                        &mut w,
                        &packages,
                        &installed,
                        page,
                        busy.as_deref(),
                        &status,
                        s,
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "folio-pkg-test-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_package_ids() {
        assert!(valid_package_id("nano"));
        assert!(valid_package_id("lua-5.4"));
        assert!(valid_package_id("folio-reader"));
        assert!(!valid_package_id(""));
        assert!(!valid_package_id("../nano"));
        assert!(!valid_package_id("--help"));
        assert!(!valid_package_id("foo/bar"));
    }

    #[test]
    fn parses_catalog_lines() {
        let raw = "# Comment\n\
            nano|9.2|Terminal text editor\n\
            folio-reader|0.2.0|E-book, CBZ and PDF reader\n\
            lua|5.4.9|Scripting language\n\
            ../bad|1.0|nope\n";
        let cat = parse_catalog(raw);
        assert_eq!(
            cat.get("nano"),
            Some(&("9.2".into(), "Terminal text editor".into()))
        );
        assert_eq!(
            cat.get("folio-reader"),
            Some(&("0.2.0".into(), "E-book, CBZ and PDF reader".into()))
        );
        assert_eq!(
            cat.get("lua"),
            Some(&("5.4.9".into(), "Scripting language".into()))
        );
        assert!(!cat.contains_key("../bad"));
    }

    #[test]
    fn discovers_ipk_files_and_merges_catalog() {
        let dir = temp_dir("catalog");
        fs::write(dir.join("nano.ipk"), b"fake").unwrap();
        fs::write(dir.join("tmux.ipk"), b"fake").unwrap();
        fs::write(dir.join("README.txt"), b"ignore").unwrap();
        fs::write(dir.join("CATALOG"), "nano|8.3|Editor for terminal\n").unwrap();

        let pkgs = discover_packages_in(&dir);
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(pkgs.len(), 2);
        assert_eq!(pkgs[0].id, "nano");
        assert_eq!(pkgs[0].version, "8.3");
        assert_eq!(pkgs[0].description, "Editor for terminal");
        assert_eq!(pkgs[0].source, PackageSource::Catalog);
        assert_eq!(pkgs[1].id, "tmux");
        assert_eq!(pkgs[1].title, "Tmux");
        assert_eq!(pkgs[1].description, "Offline Buildroot package");
    }

    #[test]
    fn discovers_custom_ipks_and_dedups_across_dirs() {
        let root = temp_dir("custom");
        let books = root.join("kindle-books");
        let notes = root.join("kindle-notes");
        fs::create_dir_all(&books).unwrap();
        fs::create_dir_all(&notes).unwrap();

        fs::write(books.join("folio-reader_0.3.0_armv7hf.ipk"), b"fake").unwrap();
        fs::write(books.join("book.epub"), b"ignore").unwrap();
        fs::write(notes.join("custom-tool.ipk"), b"fake").unwrap();

        let found = discover_custom_ipks_in(&[books.as_path(), notes.as_path(), books.as_path()]);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(found.len(), 2);
        assert_eq!(found[0].id, "custom-tool");
        assert_eq!(found[0].version, "");
        assert!(matches!(found[0].source, PackageSource::LocalFile(_)));
        assert_eq!(found[1].id, "folio-reader");
        assert_eq!(found[1].title, "Reader");
        assert_eq!(found[1].version, "0.3.0");
    }

    #[test]
    fn merges_local_catalog_and_extra_installed_packages() {
        let root = temp_dir("merged");
        let feed = root.join("feed");
        let books = root.join("kindle-books");
        fs::create_dir_all(&feed).unwrap();
        fs::create_dir_all(&books).unwrap();

        fs::write(feed.join("folio-reader.ipk"), b"fake").unwrap();
        fs::write(feed.join("CATALOG"), "folio-reader|0.2.0|E-book reader\n").unwrap();
        fs::write(books.join("folio-reader.ipk"), b"alt").unwrap();

        let installed = "folio-reader - 0.2.0\nthird-party - 1.4.0\n";
        let all = discover_all_in(&feed, &[books.as_path()], installed);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(all.len(), 3);
        assert!(matches!(all[0].source, PackageSource::LocalFile(_)));
        assert_eq!(all[0].next_action(installed), Action::Replace);
        assert_eq!(all[1].source, PackageSource::Catalog);
        assert_eq!(all[1].next_action(installed), Action::Remove);
        assert_eq!(all[2].source, PackageSource::InstalledOnly);
        assert_eq!(all[2].id, "third-party");
        assert_eq!(all[2].next_action(installed), Action::Remove);
    }

    #[test]
    fn parses_cli_install_specs_and_replacement_flags() {
        let dir = temp_dir("cli-spec");
        let ipk = dir.join("folio-reader.ipk");
        let txt = dir.join("notes.txt");
        fs::write(&ipk, b"fake").unwrap();
        fs::write(&txt, b"nope").unwrap();

        assert_eq!(
            parse_install_spec("nano").unwrap(),
            InstallSpec::Catalog("nano".into())
        );
        assert!(parse_install_spec("../bad").is_err());
        assert!(parse_install_spec(txt.to_str().unwrap()).is_err());
        assert!(parse_install_spec("/nonexistent/custom.ipk").is_err());

        let parsed = parse_install_spec(ipk.to_str().unwrap()).unwrap();
        assert_eq!(
            parsed,
            InstallSpec::LocalIpk(fs::canonicalize(&ipk).unwrap())
        );

        assert_eq!(
            opkg_install_args("/usr/share/folio/packages/nano.ipk", false),
            vec!["install", "/usr/share/folio/packages/nano.ipk"]
        );
        assert_eq!(
            opkg_install_args("/mnt/kindle-books/folio-reader.ipk", true),
            vec![
                "--force-reinstall",
                "--force-downgrade",
                "install",
                "/mnt/kindle-books/folio-reader.ipk"
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn installed_names_are_exact_matches() {
        let nano = PackageEntry {
            id: "nano".into(),
            title: "Nano".into(),
            version: String::new(),
            description: String::new(),
            source: PackageSource::Catalog,
        };
        let lua = PackageEntry {
            id: "lua".into(),
            title: "Lua".into(),
            version: String::new(),
            description: String::new(),
            source: PackageSource::Catalog,
        };
        let local_reader = PackageEntry {
            id: "folio-reader".into(),
            title: "Reader".into(),
            version: "0.3.0".into(),
            description: String::new(),
            source: PackageSource::LocalFile(PathBuf::from("/mnt/kindle-books/folio-reader.ipk")),
        };
        let list = "nano - 9.2\nlua-doc - 1.0\nfolio-reader - 0.2.0\n";
        assert_eq!(nano.next_action(list), Action::Remove);
        assert_eq!(lua.next_action(list), Action::Install);
        assert_eq!(local_reader.next_action(list), Action::Replace);
        assert!(
            local_reader
                .subtitle(list)
                .contains("v0.3.0 replaces v0.2.0")
        );
        assert_eq!(
            default_metadata("folio-browser"),
            (
                "Browser".into(),
                "Sandboxed touch web browser (NetSurf 3.11)".into()
            )
        );
    }
}
