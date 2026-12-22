//! Native Wayland session supervisor and early zram setup.
use anyhow::{Context, Result, ensure};
use folio_core::{self as paths, Component};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};
fn zram() -> Result<()> {
    let dev = Path::new("/sys/block/zram0");
    ensure!(
        fs::read_to_string(dev.join("disksize"))?.trim() == "0",
        "zram already in use"
    );
    fs::write(dev.join("comp_algorithm"), "lz4")?;
    fs::write(dev.join("disksize"), "50331648")?;
    for tool in ["mkswap", "swapon"] {
        ensure!(
            Command::new(tool).arg("/dev/zram0").status()?.success(),
            "{tool} failed"
        );
    }
    Ok(())
}
fn main() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("--zram") {
        return zram();
    }
    let here = paths::runtime()?;
    if env::var_os("FOLIO_PANEL").is_some() {
        let _ = Command::new("ip")
            .args(["link", "set", "lo", "up"])
            .status();
        // Merge pre-installed modular app metadata when an older data.ext4 overlay masks /var/lib/opkg/status.
        if let Ok(seed) = fs::read_to_string("/usr/share/folio/packages/status.seed") {
            let status_path = Path::new("/var/lib/opkg/status");
            let current = fs::read_to_string(status_path).unwrap_or_default();
            let mut merged = current.clone();
            let mut changed = false;
            for stanza in seed.split("\n\n").filter(|s| !s.trim().is_empty()) {
                if let Some(pkg) = stanza
                    .lines()
                    .find_map(|l| l.strip_prefix("Package: ").map(str::trim))
                {
                    let marker = format!("Package: {pkg}\n");
                    if !current.contains(&marker) && Path::new("/usr/bin").join(pkg).is_file() {
                        if !merged.is_empty() && !merged.ends_with("\n\n") {
                            if !merged.ends_with('\n') {
                                merged.push('\n');
                            }
                            merged.push('\n');
                        }
                        merged.push_str(stanza.trim_end());
                        merged.push_str("\n\n");
                        changed = true;
                    }
                }
            }
            if changed {
                let _ = fs::write(status_path, merged);
            }
        }
        let setting =
            fs::read_to_string(paths::config().join("folio/clean-every")).unwrap_or_default();
        let interval = match setting.trim() {
            "0" | "6" | "24" => setting.trim(),
            _ => "12",
        };
        fs::write("/sys/module/epdc_ey21/parameters/clean_every", interval)?;
    }
    for marker in ["ready", "started"] {
        let _ = fs::remove_file(here.join(marker));
    }
    for dir in [
        here.clone(),
        paths::data().join("applications"),
        paths::data().join("folio/books"),
        paths::data().join("folio/notes"),
        paths::state(),
        paths::config(),
        paths::root("XDG_CACHE_HOME", ".cache"),
    ] {
        fs::create_dir_all(dir)?;
    }
    fs::set_permissions(&here, fs::Permissions::from_mode(0o700))?;
    let envs: Vec<(String, String)> = [
        ("XDG_CURRENT_DESKTOP", "Folio".into()),
        ("XDG_SESSION_TYPE", "wayland".into()),
        ("WAYLAND_DISPLAY", "wayland-0".into()),
        ("XDG_DATA_HOME", paths::data().display().to_string()),
        ("XDG_CONFIG_HOME", paths::config().display().to_string()),
        (
            "XDG_STATE_HOME",
            paths::root("XDG_STATE_HOME", ".local/state")
                .display()
                .to_string(),
        ),
        (
            "XDG_CACHE_HOME",
            paths::root("XDG_CACHE_HOME", ".cache")
                .display()
                .to_string(),
        ),
        (
            "XDG_DATA_DIRS",
            env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into()),
        ),
        (
            "XDG_CONFIG_DIRS",
            env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".into()),
        ),
        ("GSETTINGS_BACKEND", "memory".into()),
        ("LANG", "C.UTF-8".into()),
        ("XCOMPOSEFILE", "/usr/share/folio/Compose".into()),
        ("TERM", "foot".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for name in ["control-v1", "status"] {
        let _ = fs::remove_file(here.join(name));
    }
    let launch = |part: Component| -> Result<Child> {
        part.command()
            .env_remove("DISPLAY")
            .envs(envs.iter().cloned())
            .stdin(Stdio::null())
            .spawn()
            .with_context(|| format!("launch {part:?}"))
    };
    if env::var_os("FOLIO_PANEL").is_some() {
        ensure!(
            Command::new("folio-settings")
                .arg("--apply")
                .envs(envs.iter().cloned())
                .status()?
                .success()
        );
    }
    let mut server = launch(Component::Compositor)?;
    for _ in 0..150 {
        if here.join("started").exists() {
            break;
        }
        ensure!(server.try_wait()?.is_none(), "compositor exited");
        thread::sleep(Duration::from_millis(100));
    }
    ensure!(here.join("started").exists(), "compositor timeout");
    let mut clients = Vec::new();
    for part in [Component::Home, Component::Navigation, Component::Status] {
        clients.push(launch(part)?);
    }
    let result = server.wait()?;
    for mut client in clients {
        let _ = client.kill();
        let _ = client.wait();
    }
    ensure!(result.success(), "compositor stopped");
    Ok(())
}
