//! Safe Upstart autoboot enable/disable for Folio on stock Kindle 5.6.1.1.
//! Modeled on `py/kindle-debug-rpc.conf`: USB-recoverable and non-respawning.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::Command,
};

const ETC_ROOT: &str = "/etc";
const FLAG_DIR: &str = "/mnt/us/folio";
const ENABLED_FLAG: &str = "autoboot.enabled";
const SKIP_FLAG: &str = "autoboot.skip";
const JOB_FILE: &str = "folio-autoboot.conf";
const MNTROOT: &str = "/usr/sbin/mntroot";
const INITCTL: &str = "/sbin/initctl";

pub const ENABLED_MSG: &str =
    "Folio boot enabled (delete folio/autoboot.enabled over USB to cancel)";
pub const DISABLED_MSG: &str = "Folio boot disabled - Kindle will boot stock";

pub const UPSTART_CONF: &str = concat!(
    "description \"Folio RAM chainload on boot\"\n",
    "start on (started lab126 and mounted_userstore and mounted_varLocal and framework_ready)\n",
    "stop on stopping system\n",
    "script\n",
    "    store_ready() {\n",
    "        mode=$(/usr/bin/lipc-get-prop -q -i com.lab126.volumd driveModeState) || mode=unknown\n",
    "        [ \"$mode\" = 0 ] && /usr/bin/awk '\n",
    "            $2 == \"/mnt/us\" && $3 == \"fuse.fsp\" && $4 !~ /(^|,)noexec(,|$)/ { userstore = 1 }\n",
    "            $2 == \"/var/local\" && $3 == \"ext3\" && $4 ~ /(^|,)rw(,|$)/ { private = 1 }\n",
    "            END { exit !(userstore && private) }\n",
    "        ' /proc/mounts\n",
    "    }\n",
    "    remaining=24\n",
    "    while :; do\n",
    "        if store_ready; then\n",
    "            /bin/sleep 1\n",
    "            if store_ready; then break; fi\n",
    "        fi\n",
    "        if [ \"$mode\" = 1 ]; then\n",
    "            # Plugged into a host computer in USB drive mode: do not hijack the USB export!\n",
    "            exit 0\n",
    "        fi\n",
    "        if [ \"$remaining\" -le 0 ]; then\n",
    "            exit 0\n",
    "        fi\n",
    "        remaining=$((remaining - 1))\n",
    "        /usr/bin/lipc-wait-event -s 5 com.lab126.volumd userstoreAvailable >/dev/null 2>&1 || /bin/sleep 1\n",
    "    done\n",
    "    test -f /mnt/us/folio/autoboot.enabled || exit 0\n",
    "    if [ -f /mnt/us/folio/autoboot.skip ]; then\n",
    "        rm -f /mnt/us/folio/autoboot.skip\n",
    "        exit 0\n",
    "    fi\n",
    "    test -x /mnt/us/extensions/folio/folio-loader || exit 0\n",
    "    /bin/sleep 3\n",
    "    test -f /mnt/us/folio/autoboot.enabled || exit 0\n",
    "    exec /mnt/us/extensions/folio/folio-loader boot >/dev/null 2>&1\n",
    "end script\n",
);

trait SystemControl {
    fn mount_root_rw(&mut self) -> Result<()>;
    fn mount_root_ro(&mut self) -> Result<()>;
    fn reload_upstart(&mut self) -> Result<()>;
}

struct RealSystemControl;

impl RealSystemControl {
    fn run(program: &str, args: &[&str]) -> Result<()> {
        let status = Command::new(program)
            .args(args)
            .status()
            .with_context(|| format!("failed to run {program}"))?;
        ensure!(status.success(), "{program} failed");
        Ok(())
    }
}

impl SystemControl for RealSystemControl {
    fn mount_root_rw(&mut self) -> Result<()> {
        Self::run(MNTROOT, &["rw"])
    }

    fn mount_root_ro(&mut self) -> Result<()> {
        Self::run(MNTROOT, &["ro"])
    }

    fn reload_upstart(&mut self) -> Result<()> {
        Self::run(INITCTL, &["reload-configuration"])
    }
}

struct RootRwGuard<'a, C: SystemControl> {
    sys: &'a mut C,
    restored: bool,
}

impl<'a, C: SystemControl> RootRwGuard<'a, C> {
    fn enter(sys: &'a mut C) -> Result<Self> {
        sys.mount_root_rw().context("remount / rw")?;
        Ok(Self {
            sys,
            restored: false,
        })
    }

    fn reload_upstart(&mut self) -> Result<()> {
        self.sys.reload_upstart().context("reload upstart")
    }

    fn restore(mut self) -> Result<()> {
        self.restored = true;
        self.sys.mount_root_ro().context("remount / ro")
    }
}

impl<C: SystemControl> Drop for RootRwGuard<'_, C> {
    fn drop(&mut self) {
        if !self.restored {
            let _ = self.sys.mount_root_ro();
        }
    }
}

pub fn detect_upstart_dir(etc_root: &Path) -> Result<PathBuf> {
    let upstart = etc_root.join("upstart");
    if upstart.is_dir() {
        return Ok(upstart);
    }
    let init = etc_root.join("init");
    if init.join("lab126.conf").is_file() {
        return Ok(init);
    }
    bail!("missing upstart directory")
}

fn atomic_write(dest: &Path, content: &[u8], set_mode_0644: bool) -> Result<()> {
    let parent = dest.parent().context("missing parent directory")?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .context("invalid file name")?;
    let temp = parent.join(format!("{name}.new"));
    let result = (|| -> Result<()> {
        let mut out = File::create(&temp)?;
        out.write_all(content)?;
        out.sync_all()?;
        drop(out);
        #[cfg(unix)]
        if set_mode_0644 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o644))?;
        }
        #[cfg(not(unix))]
        let _ = set_mode_0644;
        fs::rename(&temp, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn remove_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn enable_at(etc_root: &Path, flag_dir: &Path, sys: &mut impl SystemControl) -> Result<()> {
    let upstart_dir = detect_upstart_dir(etc_root)?;
    fs::create_dir_all(flag_dir)?;
    atomic_write(&flag_dir.join(ENABLED_FLAG), b"enabled\n", false)?;
    remove_if_exists(&flag_dir.join(SKIP_FLAG))?;

    let mut guard = RootRwGuard::enter(sys)?;
    atomic_write(&upstart_dir.join(JOB_FILE), UPSTART_CONF.as_bytes(), true)?;
    guard.reload_upstart()?;
    guard.restore()
}

fn disable_at(etc_root: &Path, flag_dir: &Path, sys: &mut impl SystemControl) -> Result<()> {
    remove_if_exists(&flag_dir.join(ENABLED_FLAG))?;
    remove_if_exists(&flag_dir.join(SKIP_FLAG))?;

    let candidates = [
        etc_root.join("upstart").join(JOB_FILE),
        etc_root.join("init").join(JOB_FILE),
    ];
    let existing: Vec<&Path> = candidates
        .iter()
        .map(PathBuf::as_path)
        .filter(|path| path.exists())
        .collect();
    if existing.is_empty() {
        return Ok(());
    }

    let mut guard = RootRwGuard::enter(sys)?;
    for path in existing {
        remove_if_exists(path)?;
    }
    guard.reload_upstart()?;
    guard.restore()
}

/// Installs the Upstart autoboot job and enables `/mnt/us/folio/autoboot.enabled`.
pub fn enable() -> Result<()> {
    let mut sys = RealSystemControl;
    enable_at(Path::new(ETC_ROOT), Path::new(FLAG_DIR), &mut sys)
}

/// Removes autoboot flags and deletes the Upstart job if installed.
pub fn disable() -> Result<()> {
    let mut sys = RealSystemControl;
    disable_at(Path::new(ETC_ROOT), Path::new(FLAG_DIR), &mut sys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_ID: AtomicUsize = AtomicUsize::new(0);

    fn temp_root(name: &str) -> PathBuf {
        let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "folio-autoboot-test-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[derive(Default)]
    struct MockSys {
        calls: Vec<&'static str>,
        fail_rw: bool,
        fail_reload: bool,
        fail_ro: bool,
    }

    impl SystemControl for MockSys {
        fn mount_root_rw(&mut self) -> Result<()> {
            self.calls.push("rw");
            ensure!(!self.fail_rw, "mock rw failed");
            Ok(())
        }

        fn mount_root_ro(&mut self) -> Result<()> {
            self.calls.push("ro");
            ensure!(!self.fail_ro, "mock ro failed");
            Ok(())
        }

        fn reload_upstart(&mut self) -> Result<()> {
            self.calls.push("reload");
            ensure!(!self.fail_reload, "mock reload failed");
            Ok(())
        }
    }

    #[test]
    fn upstart_conf_has_safe_guards_and_unix_newlines() {
        assert!(!UPSTART_CONF.contains('\r'));
        assert!(UPSTART_CONF.contains(
            "start on (started lab126 and mounted_userstore and mounted_varLocal and framework_ready)"
        ));
        assert!(UPSTART_CONF.contains("stop on stopping system"));
        assert!(!UPSTART_CONF.contains("respawn"));
        assert!(UPSTART_CONF.contains("if [ \"$mode\" = 1 ]; then"));
        assert!(UPSTART_CONF.contains("/mnt/us/folio/autoboot.enabled"));
        assert!(UPSTART_CONF.contains("/mnt/us/folio/autoboot.skip"));
        assert!(
            UPSTART_CONF
                .contains("exec /mnt/us/extensions/folio/folio-loader boot >/dev/null 2>&1")
        );
    }

    #[test]
    fn detects_upstart_or_init_fallback() {
        let root = temp_root("detect");
        let etc = root.join("etc");
        fs::create_dir_all(&etc).unwrap();
        assert!(detect_upstart_dir(&etc).is_err());

        // Fallback to /etc/init only when lab126.conf is present.
        let init = etc.join("init");
        fs::create_dir_all(&init).unwrap();
        assert!(detect_upstart_dir(&etc).is_err());
        fs::write(init.join("lab126.conf"), b"# lab126\n").unwrap();
        assert_eq!(detect_upstart_dir(&etc).unwrap(), init);

        // /etc/upstart takes priority over /etc/init.
        let upstart = etc.join("upstart");
        fs::create_dir_all(&upstart).unwrap();
        assert_eq!(detect_upstart_dir(&etc).unwrap(), upstart);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn enable_and_disable_round_trip() {
        let root = temp_root("roundtrip");
        let etc = root.join("etc");
        let upstart = etc.join("upstart");
        let flag_dir = root.join("folio");
        fs::create_dir_all(&upstart).unwrap();
        fs::create_dir_all(&flag_dir).unwrap();
        fs::write(flag_dir.join(SKIP_FLAG), b"skip\n").unwrap();

        let mut sys = MockSys::default();
        enable_at(&etc, &flag_dir, &mut sys).unwrap();
        assert_eq!(sys.calls, vec!["rw", "reload", "ro"]);
        assert_eq!(
            fs::read_to_string(flag_dir.join(ENABLED_FLAG)).unwrap(),
            "enabled\n"
        );
        assert!(!flag_dir.join(SKIP_FLAG).exists());
        let job = upstart.join(JOB_FILE);
        assert_eq!(fs::read_to_string(&job).unwrap(), UPSTART_CONF);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&job).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }

        // Disable removes flags and job, and reloads Upstart.
        fs::write(flag_dir.join(SKIP_FLAG), b"skip\n").unwrap();
        sys.calls.clear();
        disable_at(&etc, &flag_dir, &mut sys).unwrap();
        assert_eq!(sys.calls, vec!["rw", "reload", "ro"]);
        assert!(!flag_dir.join(ENABLED_FLAG).exists());
        assert!(!flag_dir.join(SKIP_FLAG).exists());
        assert!(!job.exists());

        // Second disable is a no-op that does not remount / rw.
        sys.calls.clear();
        disable_at(&etc, &flag_dir, &mut sys).unwrap();
        assert!(sys.calls.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn root_guard_always_remounts_ro_on_reload_error() {
        let root = temp_root("guard-error");
        let etc = root.join("etc");
        let upstart = etc.join("upstart");
        let flag_dir = root.join("folio");
        fs::create_dir_all(&upstart).unwrap();

        let mut sys = MockSys {
            fail_reload: true,
            ..Default::default()
        };
        assert!(enable_at(&etc, &flag_dir, &mut sys).is_err());
        assert_eq!(sys.calls, vec!["rw", "reload", "ro"]);

        // Disable also restores ro when reload fails.
        sys.calls.clear();
        assert!(disable_at(&etc, &flag_dir, &mut sys).is_err());
        assert_eq!(sys.calls, vec!["rw", "reload", "ro"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mount_rw_failure_does_not_call_ro() {
        let root = temp_root("rw-fail");
        let etc = root.join("etc");
        let flag_dir = root.join("folio");
        fs::create_dir_all(etc.join("upstart")).unwrap();

        let mut sys = MockSys {
            fail_rw: true,
            ..Default::default()
        };
        assert!(enable_at(&etc, &flag_dir, &mut sys).is_err());
        assert_eq!(sys.calls, vec!["rw"]);

        let _ = fs::remove_dir_all(&root);
    }
}
