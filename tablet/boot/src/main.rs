//! Early userspace for the device. KUAL boots have no USB maintenance shell.
mod report;
mod supervisor;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
const ROOT: &str = "/mnt/folio";
const FAT: &str = "/mnt/user";
const LOWER: &str = "/mnt/base";
const STORE: &str = "/mnt/store";
const KUAL: &str = "/etc/folio-kual";
const RETURN: &str = "/mnt/folio/run/user/0/folio/return-to-kindle";
const SEARCH_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
fn inherit_clock() -> Result<()> {
    let file = Path::new(FAT).join("folio/.handoff-time");
    if !file.exists() {
        return Ok(());
    }
    ensure!(fs::metadata(&file)?.len() <= 12);
    let stamp = fs::read_to_string(&file)?.trim().parse::<i64>()?;
    fs::remove_file(file)?;
    ensure!((1_735_689_600..4_102_444_800).contains(&stamp));
    let elapsed = fs::read_to_string("/proc/uptime")?
        .split('.')
        .next()
        .context("uptime")?
        .parse::<i64>()?;
    let time = libc::timespec {
        tv_sec: (stamp + elapsed) as _,
        tv_nsec: 0,
    };
    // SAFETY: time is a live, normalized timespec. The watchdog uses monotonic time.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &time) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn bb(args: &[&str]) -> Result<()> {
    ensure!(
        Command::new("/bin/busybox")
            .env("PATH", SEARCH_PATH)
            .args(args)
            .status()?
            .success(),
        "busybox {args:?} failed"
    );
    Ok(())
}
fn disk() -> Result<String> {
    for item in fs::read_dir("/sys/block")? {
        let entry = item?;
        let path = entry.path().canonicalize()?;
        if !path.to_string_lossy().contains("/50020000.mmc/") {
            continue;
        }
        let disk = entry.file_name().into_string().unwrap_or_default();
        if !disk.starts_with("mmcblk") || !disk[6..].chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let partition = path.join(format!("{disk}p4"));
        // The capacity varies by eMMC supplier. Only accept the stock user
        // partition boundary and a contained extent on the internal controller.
        let sectors = |file| -> Result<u64> { Ok(fs::read_to_string(file)?.trim().parse()?) };
        let sectors_total = sectors(path.join("size"))?;
        let first = sectors(partition.join("start"))?;
        let size = sectors(partition.join("size"))?;
        ensure!(
            first == 1_044_480
                && size >= 1_048_576
                && first
                    .checked_add(size)
                    .is_some_and(|end| end <= sectors_total),
            "unexpected eMMC layout"
        );
        return Ok(format!("/dev/{disk}p4"));
    }
    anyhow::bail!("eMMC not found")
}
#[derive(Default)]
struct Mounts {
    undo: Vec<Vec<String>>,
}
impl Mounts {
    fn mount(&mut self, args: &[&str]) -> Result<()> {
        let target = args.last().context("missing mountpoint")?;
        fs::create_dir_all(target)?;
        bb(&[&["mount"][..], args].concat())?;
        self.undo.push(vec!["umount".into(), target.to_string()]);
        Ok(())
    }
    fn attach(&mut self, device: &str, file: &str, opts: &[&str]) -> Result<()> {
        bb(&[&["losetup"][..], opts, &[device, file]].concat())?;
        self.undo
            .push(vec!["losetup".into(), "-d".into(), device.into()]);
        Ok(())
    }
    fn start(&mut self) -> Result<()> {
        let user = disk()?;
        self.attach("/dev/loop0", &user, &["-o", "8192"])?;
        self.mount(&[
            "-t",
            "vfat",
            "-o",
            "rw,noatime,nodev,nosuid,noexec,umask=077",
            "/dev/loop0",
            FAT,
        ])?;
        if let Err(e) = inherit_clock() {
            eprintln!("FOLIO clock: {e}");
        }
        let manifest = fs::read_to_string("/etc/folio-base")?;
        let digest = manifest.trim();
        ensure!(digest.len() == 64 && digest.bytes().all(|v| v.is_ascii_hexdigit()));
        let base = format!("{FAT}/folio/{digest}.sfs");
        let store = format!("{FAT}/folio/data.ext4");
        ensure!(fs::metadata(&store)?.len() == 128 * 1024 * 1024);
        let check = Command::new("/bin/busybox")
            .args(["sha256sum", &base])
            .output()?;
        ensure!(
            check.status.success() && check.stdout.starts_with(digest.as_bytes()),
            "base checksum mismatch"
        );
        self.attach("/dev/loop1", &base, &["-r"])?;
        self.mount(&["-t", "squashfs", "-o", "ro,noatime", "/dev/loop1", LOWER])?;
        self.attach("/dev/loop2", &store, &[])?;
        self.mount(&[
            "-t",
            "ext4",
            "-o",
            "rw,noatime,commit=30,errors=remount-ro",
            "/dev/loop2",
            STORE,
        ])?;
        for dir in ["upper", "work"] {
            fs::create_dir_all(Path::new(STORE).join(dir))?;
        }
        self.mount(&[
            "-t",
            "overlay",
            "-o",
            "lowerdir=/mnt/base,upperdir=/mnt/store/upper,workdir=/mnt/store/work,noatime",
            "overlay",
            ROOT,
        ])?;
        self.mount(&["--bind", "/dev", "/mnt/folio/dev"])?;
        self.mount(&[
            "-t",
            "devpts",
            "-o",
            "mode=0620,ptmxmode=0666",
            "devpts",
            "/mnt/folio/dev/pts",
        ])?;
        self.mount(&["-t", "proc", "proc", "/mnt/folio/proc"])?;
        self.mount(&["-t", "sysfs", "sysfs", "/mnt/folio/sys"])?;
        for (target, opt) in [
            ("/mnt/folio/run", "size=8m,mode=0755"),
            ("/mnt/folio/tmp", "size=24m,mode=1777"),
            ("/mnt/folio/var/cache", "size=12m"),
            ("/mnt/folio/var/log", "size=2m"),
        ] {
            self.mount(&["-t", "tmpfs", "-o", opt, "tmpfs", target])?;
        }
        fs::create_dir_all("/mnt/folio/run/user/0")?;
        fs::set_permissions("/mnt/folio/run/user/0", fs::Permissions::from_mode(0o700))?;
        fs::create_dir_all("/mnt/folio/root")?;
        bb(&["chroot", ROOT, "/usr/bin/folio-session", "--zram"])?;
        // The swap file holds a reference to the chroot's devtmpfs bind mount.
        self.undo.push(vec!["swapoff".into(), "/dev/zram0".into()]);
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        while let Some(next) = self.undo.last() {
            bb(&next.iter().map(String::as_str).collect::<Vec<_>>())?;
            self.undo.pop();
        }
        Ok(())
    }
}
fn run(start: Instant, seconds: u64, mounts: &mut Mounts) -> Result<()> {
    mounts.start()?;
    println!("FOLIO writable root mounted");
    let log = fs::File::create("/tmp/folio-session.log")?;
    let mut cmd = Command::new("/bin/busybox");
    cmd.args(["chroot", ROOT, "/usr/bin/folio-session"])
        .env_clear()
        .envs([
            ("PATH", SEARCH_PATH),
            ("HOME", "/root"),
            ("SHELL", "/bin/sh"),
            ("XDG_RUNTIME_DIR", "/run/user/0"),
            ("XDG_CACHE_HOME", "/var/cache/folio"),
            ("FOLIO_PANEL", "1"),
        ])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0);
    let release = Path::new(KUAL).exists();
    if release {
        cmd.env(
            "FOLIO_SESSION_LIMIT",
            seconds.saturating_sub(60).to_string(),
        );
    }
    let mut session = cmd.spawn()?;
    let mut next_check = 0;
    let mut snapshots = String::new();
    while start.elapsed().as_secs() + 60 < seconds && !Path::new("/tmp/folio-stop").exists() {
        if release {
            if Path::new(RETURN).exists() {
                println!("FOLIO return requested");
                break;
            }
            let elapsed = start.elapsed().as_secs();
            if elapsed >= next_check {
                next_check = elapsed + 60;
                if seconds == 360 {
                    report::snapshot(&mut snapshots, elapsed);
                }
                if supervisor::low_battery() {
                    println!("FOLIO low battery");
                    break;
                }
            }
        }
        if let Some(exit) = session.try_wait()? {
            println!("FOLIO session exited {exit}");
            break;
        }
        sleep(Duration::from_secs(1));
    }
    if seconds == 360 {
        report::snapshot(&mut snapshots, start.elapsed().as_secs());
        let _ = fs::write(format!("{FAT}/folio/last-test.txt"), snapshots);
    }
    // Terminal clients can have independent process groups. Restrict signals to this chroot.
    for sig in [libc::SIGTERM, libc::SIGKILL] {
        for p in fs::read_dir("/proc")?.flatten() {
            if let Ok(pid) = p.file_name().to_string_lossy().parse::<i32>()
                && pid > 1
                && fs::read_link(p.path().join("root")).is_ok_and(|link| link == Path::new(ROOT))
            {
                // SAFETY: pid is a positive process ID inside our chroot.
                unsafe {
                    libc::kill(pid, sig);
                }
            }
        }
        sleep(Duration::from_millis(800));
    }
    let _ = session.try_wait();
    bb(&["sync"])?;
    Ok(())
}
fn main() -> Result<()> {
    ensure!(std::process::id() == 1, "only usable as the initramfs init");
    let start = Instant::now();
    if Path::new(KUAL).exists() {
        return supervisor::supervise(start);
    }
    // SAFETY: this is the first action of a single-threaded init. Parent execs immediately.
    let pid = unsafe { libc::fork() };
    ensure!(pid >= 0, "fork failed");
    if pid != 0 {
        return Err(Command::new("/sbin/usb-init").exec().into());
    }
    desktop(
        start,
        fs::read_to_string("/etc/folio-seconds")?.trim().parse()?,
    )
}
fn desktop(start: Instant, seconds: u64) -> Result<()> {
    sleep(Duration::from_secs(15));
    let log = fs::File::create("/tmp/folio-boot.log")?;
    use std::os::fd::AsRawFd;
    // SAFETY: duplicate a live file onto the child's diagnostic streams.
    unsafe {
        libc::dup2(log.as_raw_fd(), 1);
        libc::dup2(log.as_raw_fd(), 2);
    }
    let mut mounts = Mounts::default();
    if let Err(e) = run(start, seconds, &mut mounts) {
        eprintln!("FOLIO error: {e:#}");
        if seconds == 360 && Path::new(FAT).join("folio").is_dir() {
            let _ = fs::write(
                format!("{FAT}/folio/last-test.txt"),
                format!("Boot error: {e:#}\n"),
            );
        }
    }
    for _ in 0..5 {
        match mounts.stop() {
            Ok(()) => {
                bb(&["sync"])?;
                println!("FOLIO unmounted");
                std::io::stdout().flush()?;
                return Ok(());
            }
            Err(e) => eprintln!("FOLIO retrying cleanup: {e:#}"),
        }
        sleep(Duration::from_secs(2));
    }
    anyhow::bail!("FOLIO cleanup incomplete")
}
