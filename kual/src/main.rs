//! KUAL entry point for the EY21. All volatile handoff files live in tmpfs.
use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use folio_loader::{autoboot, panel, radio};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, FileExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const EXT: &str = "/mnt/us/extensions/folio";
const WORK: &str = "/dev/shm/folio-kual";
const DATA: &str = "/mnt/us/folio/data.ext4";
const SIZE: u64 = 128 << 20;
const BASE: &str = env!("FOLIO_BASE");
const SEED: &str = env!("FOLIO_STATE");

#[derive(PartialEq, Eq, Clone, Copy)]
enum Action {
    Check,
    Stage,
    Trial,
    Start,
    AutobootOn,
    AutobootOff,
}

fn wrap_lines(msg: &str, width: usize) -> [String; 2] {
    if msg.chars().count() <= width {
        return [msg.to_string(), String::new()];
    }
    let mut first = String::new();
    let mut second = String::new();
    let mut on_second = false;
    for word in msg.split_whitespace() {
        let target = if on_second {
            &mut second
        } else {
            let needed = if first.is_empty() {
                word.chars().count()
            } else {
                first.chars().count() + 1 + word.chars().count()
            };
            if needed <= width || first.is_empty() {
                &mut first
            } else {
                on_second = true;
                &mut second
            }
        };
        if !target.is_empty() {
            target.push(' ');
        }
        target.push_str(word);
    }
    [
        first.chars().take(width).collect(),
        second.chars().take(width).collect(),
    ]
}

fn show(msg: &str) {
    println!("{msg}");
    let [line1, line2] = wrap_lines(msg, 46);
    let _ = Command::new("/usr/sbin/eips")
        .args(["1", "2", &format!("{line1:<46}")])
        .status();
    let _ = Command::new("/usr/sbin/eips")
        .args(["1", "3", &format!("{line2:<46}")])
        .status();
}
fn command(program: &str, args: &[&str]) -> Result<()> {
    ensure!(
        Command::new(program).args(args).status()?.success(),
        "{program} failed"
    );
    Ok(())
}
fn digest(mut reader: impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut reader, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn verified(name: &str, expected: &str) -> Result<Vec<u8>> {
    let path = Path::new(EXT).join("bin").join(name);
    ensure!(fs::metadata(&path)?.len() <= 8 << 20);
    let bytes = fs::read(path)?;
    ensure!(digest(bytes.as_slice())? == expected, "damaged {name}");
    Ok(bytes)
}

fn require_root() -> Result<()> {
    // SAFETY: geteuid takes no arguments and cannot fail.
    ensure!(unsafe { libc::geteuid() } == 0, "KUAL must run as root");
    Ok(())
}

fn stock() -> Result<()> {
    require_root()?;
    let board = fs::read("/proc/board_id")?;
    ensure!(
        matches!(board.get(..3), Some(b"00A" | b"015" | b"009" | b"016"))
            && fs::read_to_string("/proc/cpuinfo")?.contains("Amazon.com MX50 YOSHIME Board"),
        "expected Celeste EY21"
    );
    ensure!(
        fs::read_to_string("/proc/sys/kernel/osrelease")?.trim() == "2.6.31-rt11-lab126"
            && fs::read_to_string("/etc/prettyversion.txt")?.starts_with("Kindle 5.6.1.1 "),
        "requires stock 5.6.1.1"
    );
    let mounts = fs::read_to_string("/proc/mounts")?;
    for (path, kind, opt) in [
        ("/dev/shm", "tmpfs", "rw"),
        ("/mnt/us", "fuse.fsp", "rw"),
        ("/", "ext3", "ro"),
    ] {
        ensure!(
            mounts.lines().any(|line| {
                let cols: Vec<_> = line.split_whitespace().collect();
                cols.len() >= 4
                    && cols[1] == path
                    && cols[2] == kind
                    && cols[3].split(',').any(|s| s == opt)
            }),
            "check mount {path}"
        );
    }
    let sys = Path::new("/sys/block/mmcblk0");
    let sectors =
        |field: &str| -> Result<u64> { Ok(fs::read_to_string(sys.join(field))?.trim().parse()?) };
    let p4 = sectors("mmcblk0p4/size")?;
    ensure!(
        sectors("mmcblk0p4/start")? == 1_044_480
            && p4 >= 1_048_576
            && p4 + 1_044_480 <= sectors("size")?,
        "unsupported disk layout"
    );
    let battery =
        fs::read_to_string("/sys/devices/system/yoshi_battery/yoshi_battery0/battery_capacity")?;
    ensure!(
        (20..=100).contains(&battery.trim().trim_end_matches('%').parse::<u8>()?),
        "charge to at least 20%"
    );
    let modules = fs::read_to_string("/proc/modules")?;
    ensure!(
        !modules
            .lines()
            .any(|line| line.split_whitespace().next() == Some("pw1_chain")),
        "handoff already loaded"
    );
    Ok(())
}

fn state(create: bool) -> Result<()> {
    let seed = verified("data.ext4.gz", env!("FOLIO_GZ"))?;
    if Path::new(DATA).try_exists()? {
        let f = File::open(DATA)?;
        let mut magic = [0; 2];
        f.read_exact_at(&mut magic, 1024 + 56)?;
        ensure!(
            magic == [0x53, 0xef] && f.metadata()?.len() == SIZE,
            "unexpected existing data.ext4"
        );
        return Ok(());
    }
    // SAFETY: the path is NUL terminated. statvfs fills the output on success.
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    ensure!(unsafe { libc::statvfs(c"/mnt/us".as_ptr(), info.as_mut_ptr()) } == 0);
    // SAFETY: successful statvfs above.
    let info = unsafe { info.assume_init() };
    ensure!(
        u128::from(info.f_bavail) * u128::from(info.f_frsize) >= u128::from(SIZE) + (16 << 20),
        "free 144 MiB for first boot"
    );
    if !create {
        return Ok(());
    }
    show("Folio - preparing storage...");
    let temp = format!("{DATA}.new");
    let mut output = File::create_new(&temp).context("check data.ext4.new")?;
    let result = (|| -> Result<()> {
        let mut gz = GzDecoder::new(&seed[..]).take(SIZE + 1);
        ensure!(io::copy(&mut gz, &mut output)? == SIZE);
        output.sync_all()?;
        drop(output);
        ensure!(
            digest(File::open(&temp)?)? == SEED,
            "state verification failed"
        );
        ensure!(!Path::new(DATA).try_exists()?);
        fs::rename(&temp, DATA)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
struct Workspace;
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(WORK);
    }
}
fn misc(name: &str, path: &str) -> Result<()> {
    let list = fs::read_to_string("/proc/misc")?;
    let minor = list
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?;
            (fields.next()? == name).then_some(id)
        })
        .context("missing misc device")?;
    command("/bin/mknod", &[path, "c", "10", minor])
}
fn symbol() -> Result<String> {
    use io::BufRead;
    for line in io::BufReader::new(File::open("/proc/kallsyms")?).lines() {
        let line = line?;
        let mut fields = line.split_whitespace();
        if let Some(addr) = fields.next()
            && fields.nth(1) == Some("kallsyms_lookup_name")
        {
            let addr = u32::from_str_radix(addr, 16)?;
            ensure!((0xc0000000..0xd0000000).contains(&addr));
            return Ok(format!("symbol_lookup=0x{addr:x}"));
        }
    }
    bail!("incompatible stock symbols")
}
fn prepare(action: Action) -> Result<()> {
    stock()?;
    let lookup = symbol()?;
    DirBuilder::new()
        .mode(0o700)
        .create(WORK)
        .context("Folio busy or stale RAM directory")?;
    let _workspace = Workspace;
    std::env::set_current_dir(WORK)?;
    let sfs = File::open(format!("/mnt/us/folio/{BASE}.sfs")).context("missing system image")?;
    ensure!(digest(sfs)? == BASE, "system checksum");
    let mut kernel = verified("kernel", env!("FOLIO_KERNEL"))?;
    let duration = match action {
        Action::Trial => panel::SessionDuration::Trial,
        Action::Check
        | Action::Stage
        | Action::Start
        | Action::AutobootOn
        | Action::AutobootOff => panel::SessionDuration::Untimed,
    };
    panel::personalize(&mut kernel, duration).context("check panel calibration")?;
    let module = verified("pw1-chain.ko", env!("FOLIO_MODULE"))?;
    let client = verified("chain-client", env!("FOLIO_CLIENT"))?;
    let booting = matches!(action, Action::Start | Action::Trial);
    state(booting)?;
    if booting && let Err(err) = radio::stage_optional() {
        eprintln!("Folio radio calibration skipped: {err:#}");
    }
    if action == Action::Check {
        return Ok(());
    }
    fs::write("kernel", kernel)?;
    fs::write("pw1-chain.ko", module)?;
    fs::write("chain-client", client)?;
    command("/bin/chmod", &["700", "chain-client"])?;
    misc("watchdog", "watchdog")?;
    let jump = if action == Action::Stage {
        "allow_jump=0"
    } else {
        "allow_jump=1"
    };
    command("/sbin/insmod", &["./pw1-chain.ko", &lookup, jump])?;
    let result = (|| -> Result<()> {
        misc("pw1-chain", "device")?;
        if action == Action::Stage {
            return command("./chain-client", &["device", "kernel", "--stage-only"]);
        }
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        fs::write("/mnt/us/folio/.handoff-time", stamp.to_string())?;
        show("Folio - starting. Please wait...");
        std::thread::sleep(Duration::from_secs(3));
        let outcome = handoff();
        let _ = command("/sbin/reboot", &[]);
        outcome
    })();
    command("/sbin/rmmod", &["pw1_chain"])?;
    result
}
fn handoff() -> Result<()> {
    command("/sbin/stop", &["framework"])?;
    for service in ["wifid", "wifis"] {
        let _ = command("/sbin/stop", &[service]);
    }
    for name in ["g_file_storage", "g_ether", "arcotg_udc_yoshime", "ar6003"] {
        if fs::read_to_string("/proc/modules")?
            .lines()
            .any(|s| s.split_whitespace().next() == Some(name))
        {
            command("/sbin/rmmod", &[name])?;
        }
    }
    command("/bin/sync", &[])?;
    command(
        "./chain-client",
        &["device", "kernel", "--commit", "watchdog"],
    )?;
    bail!("handoff returned")
}

fn main() -> Result<()> {
    let arg = std::env::args().nth(1).context("expected check or start")?;
    if let Some(detached) = match arg.as_str() {
        "trial" => Some("test-boot"),
        "start" | "extended" => Some("boot"),
        _ => None,
    } {
        use std::os::unix::process::CommandExt;
        let mut child = Command::new(format!("{EXT}/folio-loader"));
        child
            .arg(detached)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir("/");
        // SAFETY: setsid is async-signal-safe and is called only in the new child.
        unsafe {
            child.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        child.spawn()?;
        return Ok(());
    }
    let action = match arg.as_str() {
        "check" => Action::Check,
        "stage" => Action::Stage,
        "test-boot" => Action::Trial,
        "boot" | "extended-boot" => Action::Start,
        "autoboot-on" => Action::AutobootOn,
        "autoboot-off" => Action::AutobootOff,
        _ => bail!("unknown action"),
    };
    let result = match action {
        Action::AutobootOn => {
            show("Folio - checking EY21...");
            prepare(Action::Check).and_then(|()| autoboot::enable())
        }
        Action::AutobootOff => {
            show("Folio - disabling boot...");
            require_root().and_then(|()| autoboot::disable())
        }
        _ => {
            show("Folio - checking EY21...");
            prepare(action)
        }
    };
    let message = match (&result, action) {
        (Ok(()), Action::AutobootOn) => autoboot::ENABLED_MSG.to_string(),
        (Ok(()), Action::AutobootOff) => autoboot::DISABLED_MSG.to_string(),
        (Ok(()), _) => "Folio ready - open KUAL to start".to_string(),
        (Err(e), _) => format!("Folio stopped - {e}"),
    };
    if let Ok(mut log) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(format!("{EXT}/last-check.txt"))
    {
        let _ = writeln!(log, "{message}");
        if let Err(error) = &result {
            let _ = writeln!(log, "{error:#}");
        }
    }
    show(&message);
    result
}
