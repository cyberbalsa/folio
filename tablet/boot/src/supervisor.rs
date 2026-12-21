//! PID 1 for the local launcher. The independent hardware watchdog remains
//! armed during cleanup. Only the child owns the desktop's mount stack.
use anyhow::{Result, ensure};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::fd::AsRawFd,
    thread::sleep,
    time::{Duration, Instant},
};

// ARM Linux UAPI linux/watchdog.h, _IOWR('W', 6, int).
const SET_TIMEOUT: libc::c_ulong = 0xc004_5706;

pub fn low_battery() -> bool {
    let gauge = "/sys/class/power_supply/bq27210-0";
    fs::read_to_string(format!("{gauge}/capacity"))
        .is_ok_and(|value| value.trim().parse::<u8>().is_ok_and(|n| n <= 15))
}

fn run(start: Instant) -> Result<()> {
    let mut watchdog = OpenOptions::new().write(true).open("/dev/watchdog")?;
    let mut seconds: libc::c_int = 30;
    // SAFETY: watchdog stays open and the in/out argument is a live int.
    let rc = unsafe { libc::ioctl(watchdog.as_raw_fd(), SET_TIMEOUT as _, &mut seconds) };
    ensure!(rc == 0 && seconds == 30, "watchdog timeout");
    let maximum = fs::read_to_string(super::KUAL)?.trim().parse::<u64>()?;
    ensure!((240..=86400).contains(&maximum), "invalid session limit");
    super::bb(&[
        "mount", "-t", "devtmpfs", "-o", "nosuid", "devtmpfs", "/dev",
    ])?;
    for (kind, path) in [("proc", "/proc"), ("sysfs", "/sys")] {
        super::bb(&["mount", "-t", kind, "-o", "nosuid,nodev,noexec", kind, path])?;
    }
    let cell = fs::read("/sys/firmware/devicetree/base/chosen/folio,session-seconds")?;
    let limit = u64::from(u32::from_be_bytes(cell.as_slice().try_into()?));
    ensure!(
        matches!(limit, 360 | 7260) && limit <= maximum,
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
    eprintln!("FOLIO local supervisor ready");
    while start.elapsed().as_secs() < limit {
        watchdog.write_all(b".")?;
        loop {
            // SAFETY: reap only our children. We do not request status data.
            let pid = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
            if pid == child {
                eprintln!("FOLIO desktop stopped");
                return Ok(());
            }
            if pid == 0 {
                break;
            }
            if pid < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error().into());
            }
        }
        sleep(Duration::from_secs(1));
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
