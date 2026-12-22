//! PID 1 for the local launcher. The independent hardware watchdog remains
//! armed during cleanup. Only the child owns the desktop's mount stack.
use anyhow::{Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

// ARM Linux UAPI linux/watchdog.h, _IOWR('W', 6, int).
const SET_TIMEOUT: libc::c_ulong = 0xc004_5706;

fn udc_state_is_plugged(state: &str) -> bool {
    matches!(
        state.trim(),
        "attached" | "powered" | "default" | "addressed" | "configured"
    )
}

fn low_battery_from(gauge: &Path, udc: &Path) -> bool {
    if fs::read_to_string(gauge.join("status"))
        .is_ok_and(|s| s.trim().eq_ignore_ascii_case("Charging"))
    {
        return false;
    }
    if let Ok(entries) = fs::read_dir(udc) {
        for entry in entries.flatten() {
            if fs::read_to_string(entry.path().join("state"))
                .is_ok_and(|s| udc_state_is_plugged(&s))
            {
                return false;
            }
        }
    }
    fs::read_to_string(gauge.join("capacity"))
        .is_ok_and(|value| value.trim().parse::<u8>().is_ok_and(|n| n <= 15))
}

pub fn low_battery() -> bool {
    low_battery_from(
        Path::new("/sys/class/power_supply/bq27210-0"),
        Path::new("/sys/class/udc"),
    )
}

fn valid_session_limit(limit: u64, maximum: u64) -> bool {
    limit == 0
        || (matches!(limit, 360 | 7260 | 28800 | 86400) && (maximum == 0 || limit <= maximum))
}

fn setup_usb_ethernet() {
    if Path::new("/sys/class/net/usb0").exists() {
        let _ = super::bb(&["ip", "addr", "add", "192.0.2.2/30", "dev", "usb0"]);
        if super::bb(&["ip", "link", "set", "usb0", "up"]).is_ok() {
            eprintln!("FOLIO USB ECM 192.0.2.2/30");
        }
    }
}

fn spawn_usb_shell() -> Option<libc::pid_t> {
    if !Path::new("/dev/ttyGS0").exists() {
        return None;
    }
    // SAFETY: called from PID 1 without active Rust worker threads.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return None;
    }
    if pid == 0 {
        // SAFETY: fresh child setting up its own controlling terminal on /dev/ttyGS0.
        unsafe {
            if libc::setsid() < 0 {
                libc::_exit(100);
            }
        }
        let Ok(tty_file) = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/ttyGS0")
        else {
            unsafe { libc::_exit(101) };
        };
        let fd = tty_file.as_raw_fd();
        let mut tty: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: fd is an open tty descriptor.
        unsafe {
            let _ = libc::ioctl(fd, libc::TIOCSCTTY as _, 0);
            if libc::tcgetattr(fd, &mut tty) == 0 {
                tty.c_cflag |= libc::CLOCAL | libc::CREAD;
                tty.c_lflag |= libc::ISIG | libc::ICANON | libc::ECHO | libc::ECHOE;
                tty.c_iflag |= libc::ICRNL;
                tty.c_oflag |= libc::OPOST | libc::ONLCR;
                let _ = libc::tcsetattr(fd, libc::TCSANOW, &tty);
            }
            let _ = libc::fcntl(fd, libc::F_SETFL, 0);
            for target in 0..3 {
                if libc::dup2(fd, target) < 0 {
                    libc::_exit(103);
                }
            }
        }
        drop(tty_file);
        let _ = Command::new("/bin/busybox")
            .arg("sh")
            .arg("-i")
            .env_clear()
            .envs([
                ("PATH", "/sbin:/bin:/usr/sbin:/usr/bin"),
                ("TERM", "vt100"),
                ("HOME", "/tmp"),
                ("PS1", "pw1-ram# "),
                ("HISTFILE", "/dev/null"),
            ])
            .exec();
        unsafe { libc::_exit(104) };
    }
    eprintln!("FOLIO USB ACM /dev/ttyGS0 shell pid={pid}");
    Some(pid)
}

fn run(start: Instant) -> Result<()> {
    let mut watchdog = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_CLOEXEC)
        .open("/dev/watchdog")?;
    let mut seconds: libc::c_int = 60;
    // SAFETY: watchdog stays open and the in/out argument is a live int.
    let rc = unsafe { libc::ioctl(watchdog.as_raw_fd(), SET_TIMEOUT as _, &mut seconds) };
    ensure!(rc == 0 && seconds == 60, "watchdog timeout");
    let maximum = fs::read_to_string(super::KUAL)?.trim().parse::<u64>()?;
    ensure!(
        maximum == 0 || (240..=86400).contains(&maximum),
        "invalid session limit"
    );
    super::bb(&[
        "mount", "-t", "devtmpfs", "-o", "nosuid", "devtmpfs", "/dev",
    ])?;
    for (kind, path) in [("proc", "/proc"), ("sysfs", "/sys")] {
        super::bb(&["mount", "-t", kind, "-o", "nosuid,nodev,noexec", kind, path])?;
    }
    let _ = super::bb(&["--install", "-s", "/bin"]);
    setup_usb_ethernet();
    let limit = match fs::read("/sys/firmware/devicetree/base/chosen/folio,session-seconds") {
        Ok(cell) => u64::from(u32::from_be_bytes(cell.as_slice().try_into()?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound && maximum == 0 => 0,
        Err(e) => return Err(e.into()),
    };
    ensure!(
        valid_session_limit(limit, maximum),
        "invalid handoff deadline"
    );
    // SAFETY: the init process is single-threaded, with no signal handlers.
    let child = unsafe { libc::fork() };
    ensure!(child >= 0, "cannot launch desktop");
    if child == 0 {
        drop(watchdog);
        let code = i32::from(super::desktop(start, limit).is_err());
        // SAFETY: the child has completed cleanup and owns no PID 1 state.
        unsafe { libc::_exit(code) }
    }
    let mut child_pidfd = super::open_pidfd(child);
    let mut shell_pid = spawn_usb_shell();
    eprintln!("FOLIO local supervisor ready");
    while limit == 0 || start.elapsed().as_secs() < limit {
        watchdog.write_all(b".")?;
        loop {
            // SAFETY: reap only our children. We do not request status data.
            let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
            if pid == child {
                if let Some(spid) = shell_pid.take() {
                    // SAFETY: terminate our own USB serial shell before rebooting.
                    unsafe {
                        libc::kill(spid, libc::SIGKILL);
                    }
                }
                eprintln!("FOLIO desktop stopped");
                return Ok(());
            }
            if shell_pid == Some(pid) {
                shell_pid = spawn_usb_shell();
                continue;
            }
            if pid == 0 {
                break;
            }
            if pid < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error().into());
            }
        }
        super::wait_pidfd(&mut child_pidfd, Duration::from_secs(20));
    }
    anyhow::bail!("session deadline")
}

pub fn supervise(start: Instant) -> Result<()> {
    if let Err(err) = run(start) {
        eprintln!("FOLIO supervisor: {err:#}");
    }
    eprintln!("FOLIO restarting Kindle");
    // SAFETY: called only by PID 1, after desktop teardown or a boot error.
    unsafe {
        libc::sync();
        libc::reboot(libc::RB_AUTOBOOT);
    }
    Err(io::Error::last_os_error().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> std::path::PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "folio-boot-sup-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn session_limits_accept_untimed_and_extended_presets() {
        assert!(valid_session_limit(0, 86400));
        assert!(valid_session_limit(0, 0));
        for preset in [360, 7260, 28800, 86400] {
            assert!(valid_session_limit(preset, 86400));
            assert!(valid_session_limit(preset, 0));
        }
        assert!(!valid_session_limit(28800, 7260));
        assert!(!valid_session_limit(86400, 28800));
        assert!(!valid_session_limit(1000, 86400));
        assert!(!valid_session_limit(1000, 0));
    }

    #[test]
    fn low_battery_ignores_charging_or_usb_attached() {
        let dir = temp_dir("battery");
        let gauge = dir.join("gauge");
        let udc = dir.join("udc");
        let udc0 = udc.join("ci_hdrc.0");
        fs::create_dir_all(&gauge).unwrap();
        fs::create_dir_all(&udc0).unwrap();

        fs::write(gauge.join("capacity"), "10\n").unwrap();
        fs::write(gauge.join("status"), "Discharging\n").unwrap();
        fs::write(udc0.join("state"), "not attached\n").unwrap();
        assert!(low_battery_from(&gauge, &udc));

        fs::write(gauge.join("status"), "Charging\n").unwrap();
        assert!(!low_battery_from(&gauge, &udc));

        fs::write(gauge.join("status"), "Discharging\n").unwrap();
        fs::write(udc0.join("state"), "configured\n").unwrap();
        assert!(!low_battery_from(&gauge, &udc));

        fs::write(udc0.join("state"), "not attached\n").unwrap();
        fs::write(gauge.join("capacity"), "16\n").unwrap();
        assert!(!low_battery_from(&gauge, &udc));

        let _ = fs::remove_dir_all(&dir);
    }
}
