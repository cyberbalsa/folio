//! Hardened multi-layer Linux sandbox launcher for `netsurf-folio`.
//!
//! Isolation layers applied before `execve("/usr/lib/folio/netsurf-folio")`:
//! 1. Anonymous `socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC)` + shared `memfd` RGBX8888
//!    framebuffer (`758 * 1024 * 4` bytes). Only those two FDs lose `FD_CLOEXEC` before `execve`.
//! 2. Namespace isolation via `unshare(CLONE_NEWPID | CLONE_NEWIPC | CLONE_NEWUTS)` + shim `fork()`
//!    so the engine runs as PID 1 in its own PID namespace (gracefully degrades when unprivileged).
//! 3. Resource limits: `RLIMIT_AS = 144 MiB`, `RLIMIT_FSIZE = 16 MiB`, `RLIMIT_NOFILE = 64`,
//!    `RLIMIT_CORE = 0`.
//! 4. Privilege drop to `65534:65534` (`nobody`) with `setgroups(0, NULL)`.
//! 5. `PR_SET_DUMPABLE = 0` and `PR_SET_NO_NEW_PRIVS = 1`.
//! 6. Linux Landlock LSM via direct syscalls (`444`, `445`, `446`): read-only access to required
//!    runtime libraries/certs/fonts/DNS config and read-write access ONLY to `/tmp/folio-web-cache`.
//!    All user data (`/mnt`, `/root`, `/run`, `/var`, `/etc/wpa_supplicant*`, `/sys`, `/proc`,
//!    `/dev/fb0`, `/dev/input`) is denied by the kernel.
use crate::ipc::{EngineCommand, EngineEvent, EngineSandboxFlags, RawFrame};
use anyhow::{Context, Result, anyhow, bail, ensure};
use folio_core::TextFont;
use std::{
    env,
    ffi::CString,
    fs,
    io::{self, Read},
    mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    ptr, slice, thread,
    time::Duration,
};

pub const DEFAULT_ENGINE_BIN: &str = "/usr/lib/folio/netsurf-folio";
pub const DEFAULT_CACHE_DIR: &str = "/tmp/folio-web-cache";
pub const CA_CERT_FILE: &str = "/etc/ssl/certs/ca-certificates.crt";

pub const FB_MAX_W: usize = 758;
pub const FB_MAX_H: usize = 1024;
pub const FB_BPP: usize = 4;
pub const FB_BYTE_LEN: usize = FB_MAX_W * FB_MAX_H * FB_BPP;

pub const RLIMIT_AS_BYTES: libc::rlim_t = 144 * 1024 * 1024;
pub const RLIMIT_FSIZE_BYTES: libc::rlim_t = 16 * 1024 * 1024;
pub const RLIMIT_NOFILE_COUNT: libc::rlim_t = 64;
pub const RLIMIT_CORE_BYTES: libc::rlim_t = 0;

pub const NOBODY_UID: libc::uid_t = 65534;
pub const NOBODY_GID: libc::gid_t = 65534;

// Linux Landlock syscall numbers are identical on ARM EABI (32-bit) and x86_64.
pub const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
pub const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
pub const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

pub const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
pub const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

pub const LANDLOCK_ACCESS_FS_EXECUTE: u64 = 1 << 0;
pub const LANDLOCK_ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
pub const LANDLOCK_ACCESS_FS_READ_FILE: u64 = 1 << 2;
pub const LANDLOCK_ACCESS_FS_READ_DIR: u64 = 1 << 3;
pub const LANDLOCK_ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
pub const LANDLOCK_ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
pub const LANDLOCK_ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
pub const LANDLOCK_ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
pub const LANDLOCK_ACCESS_FS_MAKE_REG: u64 = 1 << 8;
pub const LANDLOCK_ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
pub const LANDLOCK_ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
pub const LANDLOCK_ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
pub const LANDLOCK_ACCESS_FS_MAKE_SYM: u64 = 1 << 12;
pub const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13;
pub const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;
pub const LANDLOCK_ACCESS_FS_IOCTL_DEV: u64 = 1 << 15;

const PR_ARG_ZERO: libc::c_ulong = 0;
const PR_ARG_ONE: libc::c_ulong = 1;

const SETUP_TAG_FLAGS: u8 = 0;
const SETUP_TAG_EXEC_ERR: u8 = 1;

const SETUP_BIT_PID_NS: u8 = 1 << 0;
const SETUP_BIT_NON_ROOT: u8 = 1 << 1;
const SETUP_BIT_LANDLOCK: u8 = 1 << 2;
const SETUP_BIT_RLIMITS: u8 = 1 << 3;
const SETUP_BIT_NO_NEW_PRIVS: u8 = 1 << 4;

/// Kernel `struct landlock_ruleset_attr` (8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LandlockRulesetAttr {
    pub handled_access_fs: u64,
}

/// Kernel `struct landlock_path_beneath_attr` (12 bytes, packed per `<linux/landlock.h>`).
#[repr(C, packed)]
#[derive(Clone, Copy, Debug)]
pub struct LandlockPathBeneathAttr {
    pub allowed_access: u64,
    pub parent_fd: libc::c_int,
}

/// Returns the `handled_access_fs` mask supported by the running kernel's Landlock ABI.
pub const fn landlock_handled_access_fs(abi_version: i32) -> u64 {
    if abi_version <= 0 {
        return 0;
    }
    let mut mask = LANDLOCK_ACCESS_FS_EXECUTE
        | LANDLOCK_ACCESS_FS_WRITE_FILE
        | LANDLOCK_ACCESS_FS_READ_FILE
        | LANDLOCK_ACCESS_FS_READ_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_FILE
        | LANDLOCK_ACCESS_FS_MAKE_CHAR
        | LANDLOCK_ACCESS_FS_MAKE_DIR
        | LANDLOCK_ACCESS_FS_MAKE_REG
        | LANDLOCK_ACCESS_FS_MAKE_SOCK
        | LANDLOCK_ACCESS_FS_MAKE_FIFO
        | LANDLOCK_ACCESS_FS_MAKE_BLOCK
        | LANDLOCK_ACCESS_FS_MAKE_SYM;
    if abi_version >= 2 {
        mask |= LANDLOCK_ACCESS_FS_REFER;
    }
    if abi_version >= 3 {
        mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
    }
    if abi_version >= 5 {
        mask |= LANDLOCK_ACCESS_FS_IOCTL_DEV;
    }
    mask
}

/// Read-only access mask for a Landlock rule (directory vs regular file/device).
pub const fn landlock_ro_mask(handled: u64, is_dir: bool, allow_null_write: bool) -> u64 {
    if is_dir {
        (LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_READ_DIR)
            & handled
    } else if allow_null_write {
        (LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_WRITE_FILE) & handled
    } else {
        LANDLOCK_ACCESS_FS_READ_FILE & handled
    }
}

/// Read-write access mask for `/tmp/folio-web-cache` (deliberately excludes execute and device/socket creation).
pub const fn landlock_rw_cache_mask(handled: u64) -> u64 {
    (LANDLOCK_ACCESS_FS_READ_FILE
        | LANDLOCK_ACCESS_FS_WRITE_FILE
        | LANDLOCK_ACCESS_FS_READ_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_FILE
        | LANDLOCK_ACCESS_FS_MAKE_DIR
        | LANDLOCK_ACCESS_FS_MAKE_REG
        | LANDLOCK_ACCESS_FS_MAKE_SYM
        | LANDLOCK_ACCESS_FS_REFER
        | LANDLOCK_ACCESS_FS_TRUNCATE)
        & handled
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParentSandboxStatus {
    pub pid_ns: bool,
    pub non_root: bool,
    pub landlock: bool,
    pub rlimits: bool,
    pub no_new_privs: bool,
}

impl ParentSandboxStatus {
    pub const fn from_setup_bits(bits: u8) -> Self {
        Self {
            pid_ns: (bits & SETUP_BIT_PID_NS) != 0,
            non_root: (bits & SETUP_BIT_NON_ROOT) != 0,
            landlock: (bits & SETUP_BIT_LANDLOCK) != 0,
            rlimits: (bits & SETUP_BIT_RLIMITS) != 0,
            no_new_privs: (bits & SETUP_BIT_NO_NEW_PRIVS) != 0,
        }
    }

    pub const fn is_strong(self, engine: EngineSandboxFlags) -> bool {
        (self.landlock || engine.seccomp_active)
            && (self.non_root || engine.non_root_uid)
            && self.no_new_privs
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug)]
enum LandlockRuleKind {
    ReadOnly,
    ReadOnlyOrNullWrite,
    ReadWriteCache,
}

struct PreparedLandlockRule {
    path: CString,
    kind: LandlockRuleKind,
}

struct MmapFb {
    ptr: *mut u8,
    len: usize,
}

impl MmapFb {
    fn map(fd: RawFd, len: usize) -> Result<Self> {
        let addr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error()).context("mmap shared framebuffer");
        }
        Ok(Self {
            ptr: addr.cast::<u8>(),
            len,
        })
    }

    fn as_slice(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for MmapFb {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
    }
}

struct FdReader(RawFd);

impl Read for FdReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(err);
        }
    }
}

pub fn engine_binary_path() -> PathBuf {
    env::var_os("FOLIO_NETSURF_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_ENGINE_BIN))
}

/// Recursively deletes all entries inside `dir` without following symlinks outside `dir`.
pub fn wipe_cache_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_dir() {
            wipe_cache_dir(&path);
            let _ = fs::remove_dir(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Creates or cleans the private engine cache directory with `0700` permissions
/// and `65534:65534` ownership when running as root.
pub fn prepare_cache_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        wipe_cache_dir(dir);
    } else {
        fs::create_dir_all(dir).with_context(|| format!("create cache dir {}", dir.display()))?;
    }
    let c_dir = CString::new(dir.as_os_str().as_bytes()).context("invalid cache dir path")?;
    unsafe {
        if libc::chmod(c_dir.as_ptr(), 0o700) != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("chmod 0700 {}", dir.display()));
        }
        if libc::geteuid() == 0 && libc::chown(c_dir.as_ptr(), NOBODY_UID, NOBODY_GID) != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("chown nobody {}", dir.display()));
        }
    }
    Ok(())
}

fn create_socketpair() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    let rc = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("socketpair(AF_UNIX)");
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn create_memfd_fb() -> Result<(OwnedFd, MmapFb)> {
    let name = CString::new("folio-web-fb").expect("valid memfd name");
    let raw = unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error()).context("memfd_create(folio-web-fb)");
    }
    #[allow(clippy::unnecessary_cast)]
    let fd = raw as i32;
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::ftruncate(owned.as_raw_fd(), FB_BYTE_LEN as libc::off_t) } != 0 {
        return Err(io::Error::last_os_error()).context("ftruncate memfd framebuffer");
    }
    let map = MmapFb::map(owned.as_raw_fd(), FB_BYTE_LEN)?;
    Ok((owned, map))
}

fn create_cloexec_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error()).context("pipe2(O_CLOEXEC)");
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn build_landlock_rules(cache_dir: &Path) -> Result<Vec<PreparedLandlockRule>> {
    let ro_paths: &[(&str, LandlockRuleKind)] = &[
        ("/usr", LandlockRuleKind::ReadOnly),
        ("/lib", LandlockRuleKind::ReadOnly),
        ("/lib64", LandlockRuleKind::ReadOnly),
        ("/etc/ssl", LandlockRuleKind::ReadOnly),
        ("/etc/resolv.conf", LandlockRuleKind::ReadOnly),
        ("/run/resolv.conf", LandlockRuleKind::ReadOnly),
        ("/etc/hosts", LandlockRuleKind::ReadOnly),
        ("/etc/fonts", LandlockRuleKind::ReadOnly),
        ("/etc/nsswitch.conf", LandlockRuleKind::ReadOnly),
        ("/dev/null", LandlockRuleKind::ReadOnlyOrNullWrite),
        ("/dev/urandom", LandlockRuleKind::ReadOnly),
        ("/dev/zero", LandlockRuleKind::ReadOnly),
    ];

    let mut rules = Vec::with_capacity(ro_paths.len() + 1);
    for &(path, kind) in ro_paths {
        rules.push(PreparedLandlockRule {
            path: CString::new(path)?,
            kind,
        });
    }
    rules.push(PreparedLandlockRule {
        path: CString::new(cache_dir.as_os_str().as_bytes())?,
        kind: LandlockRuleKind::ReadWriteCache,
    });
    Ok(rules)
}

/// Async-signal-safe Landlock enforcement inside the forked child before `execve`.
unsafe fn apply_landlock_in_child(rules: &[PreparedLandlockRule]) -> bool {
    let abi_raw = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            ptr::null::<LandlockRulesetAttr>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi_raw < 1 || abi_raw > i32::MAX as libc::c_long {
        return false;
    }
    let abi = abi_raw as i32;

    let handled = landlock_handled_access_fs(abi);
    let attr = LandlockRulesetAttr {
        handled_access_fs: handled,
    };
    let ruleset_raw = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &attr as *const LandlockRulesetAttr,
            mem::size_of::<LandlockRulesetAttr>(),
            0u32,
        )
    };
    if ruleset_raw < 0 || ruleset_raw > i32::MAX as libc::c_long {
        return false;
    }
    let ruleset_fd = ruleset_raw as i32;

    for rule in rules {
        let parent_fd = unsafe { libc::open(rule.path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if parent_fd < 0 {
            continue;
        }
        let mut st: libc::stat = unsafe { mem::zeroed() };
        let is_dir = unsafe { libc::fstat(parent_fd, &mut st) } == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let allowed_access = match rule.kind {
            LandlockRuleKind::ReadOnly => landlock_ro_mask(handled, is_dir, false),
            LandlockRuleKind::ReadOnlyOrNullWrite => landlock_ro_mask(handled, is_dir, true),
            LandlockRuleKind::ReadWriteCache => landlock_rw_cache_mask(handled),
        };
        if allowed_access != 0 {
            let path_attr = LandlockPathBeneathAttr {
                allowed_access,
                parent_fd,
            };
            let _ = unsafe {
                libc::syscall(
                    SYS_LANDLOCK_ADD_RULE,
                    ruleset_fd,
                    LANDLOCK_RULE_PATH_BENEATH,
                    &path_attr as *const LandlockPathBeneathAttr,
                    0u32,
                )
            };
        }
        unsafe {
            libc::close(parent_fd);
        }
    }

    let restricted = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd, 0u32) } == 0;
    unsafe {
        libc::close(ruleset_fd);
    }
    restricted
}

macro_rules! set_rlim {
    ($res:expr, $val:expr) => {{
        let lim = libc::rlimit {
            rlim_cur: $val,
            rlim_max: $val,
        };
        unsafe { libc::setrlimit($res, &lim) == 0 }
    }};
}

unsafe fn clear_cloexec(fd: RawFd) -> bool {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return false;
    }
    unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == 0 }
}

unsafe fn write_all_raw(fd: RawFd, data: &[u8]) {
    let mut written = 0usize;
    while written < data.len() {
        let rc = unsafe { libc::write(fd, data[written..].as_ptr().cast(), data.len() - written) };
        if rc <= 0 {
            break;
        }
        written += rc as usize;
    }
}

struct ChildLaunchSpec<'a> {
    bin_cstr: &'a CString,
    argv_ptrs: &'a [*const libc::c_char],
    envp_ptrs: &'a [*const libc::c_char],
    rules: &'a [PreparedLandlockRule],
    child_ipc_fd: RawFd,
    child_fb_fd: RawFd,
    status_write_fd: RawFd,
    is_root: bool,
}

unsafe fn run_sandboxed_child(spec: &ChildLaunchSpec<'_>, pid_ns_active: bool) -> ! {
    let mut setup_bits: u8 = 0;
    if pid_ns_active {
        setup_bits |= SETUP_BIT_PID_NS;
    }

    let rlim_ok = set_rlim!(libc::RLIMIT_AS, RLIMIT_AS_BYTES)
        && set_rlim!(libc::RLIMIT_FSIZE, RLIMIT_FSIZE_BYTES)
        && set_rlim!(libc::RLIMIT_NOFILE, RLIMIT_NOFILE_COUNT)
        && set_rlim!(libc::RLIMIT_CORE, RLIMIT_CORE_BYTES);
    if rlim_ok {
        setup_bits |= SETUP_BIT_RLIMITS;
    }

    if spec.is_root {
        let drop_ok = unsafe {
            libc::setgroups(0, ptr::null()) == 0
                && libc::setresgid(NOBODY_GID, NOBODY_GID, NOBODY_GID) == 0
                && libc::setresuid(NOBODY_UID, NOBODY_UID, NOBODY_UID) == 0
                && libc::geteuid() == NOBODY_UID
        };
        if drop_ok {
            setup_bits |= SETUP_BIT_NON_ROOT;
        }
    } else if unsafe { libc::geteuid() } != 0 {
        setup_bits |= SETUP_BIT_NON_ROOT;
    }

    unsafe {
        let _ = libc::prctl(
            libc::PR_SET_DUMPABLE,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
        );
        if libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            PR_ARG_ONE,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
            PR_ARG_ZERO,
        ) == 0
        {
            setup_bits |= SETUP_BIT_NO_NEW_PRIVS;
        }
    }

    if unsafe { apply_landlock_in_child(spec.rules) } {
        setup_bits |= SETUP_BIT_LANDLOCK;
    }

    unsafe {
        write_all_raw(spec.status_write_fd, &[SETUP_TAG_FLAGS, setup_bits]);
    }

    // Clear FD_CLOEXEC ONLY on the two explicitly shared IPC/framebuffer descriptors.
    let _ = unsafe { clear_cloexec(spec.child_ipc_fd) };
    let _ = unsafe { clear_cloexec(spec.child_fb_fd) };

    // Close every fd > 2 except the two engine descriptors and our CLOEXEC status pipe.
    let max_fd = unsafe {
        let raw = libc::sysconf(libc::_SC_OPEN_MAX);
        #[allow(clippy::unnecessary_cast)]
        let n = if raw < 0 { 1024 } else { raw as i32 };
        n.clamp(64, 4096)
    };
    for fd in 3..max_fd {
        if fd != spec.child_ipc_fd && fd != spec.child_fb_fd && fd != spec.status_write_fd {
            unsafe {
                libc::close(fd);
            }
        }
    }

    unsafe {
        libc::execve(
            spec.bin_cstr.as_ptr(),
            spec.argv_ptrs.as_ptr(),
            spec.envp_ptrs.as_ptr(),
        );
        let err_byte = io::Error::last_os_error()
            .raw_os_error()
            .and_then(|e| u8::try_from(e).ok())
            .unwrap_or(libc::ENOENT as u8);
        write_all_raw(spec.status_write_fd, &[SETUP_TAG_EXEC_ERR, err_byte]);
        libc::_exit(127);
    }
}

pub struct SandboxEngine {
    child_pid: libc::pid_t,
    ipc_fd: OwnedFd,
    fb: MmapFb,
    cache_dir: PathBuf,
    parent_status: ParentSandboxStatus,
    engine_status: EngineSandboxFlags,
    alive: bool,
}

impl SandboxEngine {
    pub fn spawn(width: i32, height: i32, js_enabled: bool, font_mode: TextFont) -> Result<Self> {
        let bin_path = engine_binary_path();
        ensure!(
            bin_path.is_file(),
            "Browser engine not found at {}",
            bin_path.display()
        );
        let cache_dir = PathBuf::from(DEFAULT_CACHE_DIR);
        prepare_cache_dir(&cache_dir)?;

        let (parent_ipc, child_ipc) = create_socketpair()?;
        let (fb_fd, fb_map) = create_memfd_fb()?;
        let (status_read, status_write) = create_cloexec_pipe()?;

        let w = width.clamp(1, FB_MAX_W as i32);
        let h = height.clamp(1, FB_MAX_H as i32);

        // Pre-allocate all C strings and pointer arrays BEFORE fork() for strict async-signal safety.
        let bin_cstr =
            CString::new(bin_path.as_os_str().as_bytes()).context("invalid engine binary path")?;
        let argv_ptrs: [*const libc::c_char; 2] = [bin_cstr.as_ptr(), ptr::null()];

        let env_strings = [
            CString::new(format!("FOLIO_IPC_FD={}", child_ipc.as_raw_fd()))?,
            CString::new(format!("FOLIO_FB_FD={}", fb_fd.as_raw_fd()))?,
            CString::new(format!("FOLIO_WIDTH={w}"))?,
            CString::new(format!("FOLIO_HEIGHT={h}"))?,
            CString::new(format!("FOLIO_JS={}", u8::from(js_enabled)))?,
            CString::new(format!("FOLIO_FONT_MODE={}", font_mode.as_str()))?,
            CString::new(format!("HOME={}", cache_dir.display()))?,
            CString::new(format!("SSL_CERT_FILE={CA_CERT_FILE}"))?,
        ];
        let mut envp_ptrs: Vec<*const libc::c_char> =
            env_strings.iter().map(|s| s.as_ptr()).collect();
        envp_ptrs.push(ptr::null());

        let landlock_rules = build_landlock_rules(&cache_dir)?;
        let is_root = unsafe { libc::geteuid() } == 0;

        let parent_ipc_raw = parent_ipc.as_raw_fd();
        let child_ipc_raw = child_ipc.as_raw_fd();
        let fb_raw = fb_fd.as_raw_fd();
        let status_read_raw = status_read.as_raw_fd();
        let status_write_raw = status_write.as_raw_fd();

        let launch_spec = ChildLaunchSpec {
            bin_cstr: &bin_cstr,
            argv_ptrs: &argv_ptrs,
            envp_ptrs: &envp_ptrs,
            rules: &landlock_rules,
            child_ipc_fd: child_ipc_raw,
            child_fb_fd: fb_raw,
            status_write_fd: status_write_raw,
            is_root,
        };

        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error()).context("fork sandbox worker");
        }
        if pid == 0 {
            unsafe {
                libc::close(parent_ipc_raw);
                libc::close(status_read_raw);
            }

            if is_root {
                let ns_flags = libc::CLONE_NEWPID | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS;
                if unsafe { libc::unshare(ns_flags) } == 0 {
                    let grandchild = unsafe { libc::fork() };
                    if grandchild == 0 {
                        // Grandchild is PID 1 in the isolated PID namespace.
                        unsafe {
                            run_sandboxed_child(&launch_spec, true);
                        }
                    } else if grandchild > 0 {
                        // Namespace shim: close IPC/FB/status fds and forward grandchild exit status.
                        unsafe {
                            libc::close(child_ipc_raw);
                            libc::close(fb_raw);
                            libc::close(status_write_raw);
                            let mut status: libc::c_int = 0;
                            loop {
                                let wpid = libc::waitpid(grandchild, &mut status, 0);
                                if wpid < 0 {
                                    if io::Error::last_os_error().raw_os_error()
                                        == Some(libc::EINTR)
                                    {
                                        continue;
                                    }
                                    libc::_exit(1);
                                }
                                break;
                            }
                            if libc::WIFEXITED(status) {
                                libc::_exit(libc::WEXITSTATUS(status));
                            }
                            if libc::WIFSIGNALED(status) {
                                libc::_exit(128 + libc::WTERMSIG(status));
                            }
                            libc::_exit(1);
                        }
                    }
                    // If grandchild fork failed, fall through without PID namespace.
                }
            }

            unsafe {
                run_sandboxed_child(&launch_spec, false);
            }
        }

        // Parent closes child-only descriptors immediately.
        drop(child_ipc);
        drop(fb_fd);
        drop(status_write);

        // Read sandbox setup status and execve result from CLOEXEC status pipe.
        let mut status_buf = [0u8; 8];
        let mut read_len = 0usize;
        let mut reader = FdReader(status_read.as_raw_fd());
        while read_len < status_buf.len() {
            match reader.read(&mut status_buf[read_len..]) {
                Ok(0) => break,
                Ok(n) => read_len += n,
                Err(e) => {
                    let _ = reap_child(pid);
                    return Err(e).context("read sandbox startup status");
                }
            }
        }
        drop(status_read);

        let mut parent_status = ParentSandboxStatus::default();
        let mut exec_errno: Option<i32> = None;
        let mut idx = 0usize;
        while idx + 1 < read_len {
            match status_buf[idx] {
                SETUP_TAG_FLAGS => {
                    parent_status = ParentSandboxStatus::from_setup_bits(status_buf[idx + 1]);
                }
                SETUP_TAG_EXEC_ERR => {
                    exec_errno = Some(i32::from(status_buf[idx + 1]));
                }
                _ => {}
            }
            idx += 2;
        }
        if let Some(code) = exec_errno {
            let _ = reap_child(pid);
            let err = io::Error::from_raw_os_error(code);
            bail!("Failed to start {}: {err}", bin_path.display());
        }

        Ok(Self {
            child_pid: pid,
            ipc_fd: parent_ipc,
            fb: fb_map,
            cache_dir,
            parent_status,
            engine_status: EngineSandboxFlags::default(),
            alive: true,
        })
    }

    pub fn send_cmd(&mut self, cmd: &EngineCommand) -> Result<()> {
        ensure!(self.alive, "sandbox engine is stopped");
        let bytes = cmd.to_frame()?.encode()?;
        let mut sent = 0usize;
        while sent < bytes.len() {
            let rc = unsafe {
                libc::send(
                    self.ipc_fd.as_raw_fd(),
                    bytes[sent..].as_ptr().cast(),
                    bytes.len() - sent,
                    libc::MSG_NOSIGNAL,
                )
            };
            if rc > 0 {
                sent += rc as usize;
                continue;
            }
            if rc == 0 {
                self.alive = false;
                bail!("sandbox engine closed IPC channel");
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            self.alive = false;
            return Err(err).context("send command to sandbox engine");
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn poll_event(&mut self) -> Result<Option<EngineEvent>> {
        if !self.alive {
            return Ok(None);
        }
        let mut pfd = libc::pollfd {
            fd: self.ipc_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                return Ok(None);
            }
            self.alive = false;
            return Err(err).context("poll sandbox IPC");
        }
        if rc == 0 {
            return Ok(None);
        }
        if (pfd.revents & libc::POLLIN) != 0 {
            let mut reader = FdReader(self.ipc_fd.as_raw_fd());
            let frame = match RawFrame::read_from(&mut reader) {
                Ok(f) => f,
                Err(e) => {
                    self.alive = false;
                    return Err(e);
                }
            };
            let evt = EngineEvent::from_frame(frame)?;
            if let EngineEvent::Sandbox(flags) = evt {
                self.engine_status = flags;
            }
            return Ok(Some(evt));
        }
        if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
            self.alive = false;
            return Err(anyhow!("sandbox engine disconnected"));
        }
        Ok(None)
    }

    /// Duplicates `FOLIO_IPC_FD` with `FD_CLOEXEC` for a dedicated blocking reader thread.
    pub fn clone_ipc_reader_fd(&self) -> Result<OwnedFd> {
        let fd = unsafe { libc::fcntl(self.ipc_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("dup IPC fd for reader thread");
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn fb_slice(&self) -> &[u8] {
        self.fb.as_slice()
    }

    pub fn parent_status(&self) -> ParentSandboxStatus {
        self.parent_status
    }

    pub fn engine_status(&self) -> EngineSandboxFlags {
        self.engine_status
    }

    pub fn set_engine_status(&mut self, flags: EngineSandboxFlags) {
        self.engine_status = flags;
    }

    pub fn mark_dead(&mut self) {
        self.alive = false;
    }

    pub fn is_alive(&mut self) -> bool {
        if !self.alive || self.child_pid <= 0 {
            return false;
        }
        let mut status: libc::c_int = 0;
        let rc = unsafe { libc::waitpid(self.child_pid, &mut status, libc::WNOHANG) };
        if rc == 0 {
            true
        } else {
            self.alive = false;
            self.child_pid = 0;
            false
        }
    }

    pub fn restart(
        &mut self,
        width: i32,
        height: i32,
        js_enabled: bool,
        font_mode: TextFont,
    ) -> Result<()> {
        self.shutdown_worker();
        let fresh = Self::spawn(width, height, js_enabled, font_mode)?;
        *self = fresh;
        Ok(())
    }

    fn shutdown_worker(&mut self) {
        if self.alive {
            let _ = self.send_cmd(&EngineCommand::Quit);
        }
        self.alive = false;
        unsafe {
            let _ = libc::shutdown(self.ipc_fd.as_raw_fd(), libc::SHUT_RDWR);
        }
        if self.child_pid > 0 {
            let pid = self.child_pid;
            self.child_pid = 0;
            terminate_and_reap(pid);
        }
        wipe_cache_dir(&self.cache_dir);
    }
}

impl Drop for SandboxEngine {
    fn drop(&mut self) {
        self.shutdown_worker();
    }
}

fn reap_child(pid: libc::pid_t) -> bool {
    if pid <= 0 {
        return true;
    }
    let mut status: libc::c_int = 0;
    loop {
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc >= 0 {
            return true;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return false;
    }
}

fn terminate_and_reap(pid: libc::pid_t) {
    let mut status: libc::c_int = 0;
    for _ in 0..12 {
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc != 0 {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    unsafe {
        let _ = libc::kill(pid, libc::SIGTERM);
    }
    for _ in 0..8 {
        let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
        if rc != 0 {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    unsafe {
        let _ = libc::kill(pid, libc::SIGKILL);
    }
    let _ = reap_child(pid);
}

/// Ignores `SIGPIPE` so a crashed sandbox engine never terminates the trusted UI shell.
pub fn ignore_sigpipe() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "folio-browser-sbx-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn landlock_struct_layouts_match_kernel_uapi() {
        assert_eq!(mem::size_of::<LandlockRulesetAttr>(), 8);
        assert_eq!(mem::size_of::<LandlockPathBeneathAttr>(), 12);
        assert_eq!(mem::align_of::<LandlockPathBeneathAttr>(), 1);
        assert_eq!(SYS_LANDLOCK_CREATE_RULESET, 444);
        assert_eq!(SYS_LANDLOCK_ADD_RULE, 445);
        assert_eq!(SYS_LANDLOCK_RESTRICT_SELF, 446);
    }

    #[test]
    fn landlock_abi_masks_are_least_privilege() {
        assert_eq!(landlock_handled_access_fs(0), 0);
        let abi1 = landlock_handled_access_fs(1);
        let abi2 = landlock_handled_access_fs(2);
        let abi3 = landlock_handled_access_fs(3);
        let abi5 = landlock_handled_access_fs(5);

        assert_eq!(abi1, 0x1fff);
        assert_eq!(abi2, abi1 | LANDLOCK_ACCESS_FS_REFER);
        assert_eq!(abi3, abi2 | LANDLOCK_ACCESS_FS_TRUNCATE);
        assert_eq!(abi5, abi3 | LANDLOCK_ACCESS_FS_IOCTL_DEV);

        // Read-only file rule must never contain directory-only rights (prevents kernel EINVAL).
        let ro_file = landlock_ro_mask(abi5, false, false);
        assert_eq!(ro_file, LANDLOCK_ACCESS_FS_READ_FILE);
        assert_eq!(ro_file & LANDLOCK_ACCESS_FS_READ_DIR, 0);

        // Read-only directory rule allows execute + read file + read dir only.
        let ro_dir = landlock_ro_mask(abi5, true, false);
        assert_eq!(
            ro_dir,
            LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_READ_DIR
        );

        // Cache directory RW rule must never allow executing downloaded binaries or creating devices/sockets.
        let rw_cache = landlock_rw_cache_mask(abi5);
        assert_eq!(rw_cache & LANDLOCK_ACCESS_FS_EXECUTE, 0);
        assert_eq!(rw_cache & LANDLOCK_ACCESS_FS_MAKE_CHAR, 0);
        assert_eq!(rw_cache & LANDLOCK_ACCESS_FS_MAKE_BLOCK, 0);
        assert_eq!(rw_cache & LANDLOCK_ACCESS_FS_MAKE_SOCK, 0);
        assert_eq!(rw_cache & LANDLOCK_ACCESS_FS_MAKE_FIFO, 0);
        assert_ne!(rw_cache & LANDLOCK_ACCESS_FS_WRITE_FILE, 0);
        assert_ne!(rw_cache & LANDLOCK_ACCESS_FS_MAKE_REG, 0);
        assert_ne!(rw_cache & LANDLOCK_ACCESS_FS_TRUNCATE, 0);
    }

    #[test]
    fn cache_wipe_removes_nested_entries_without_following_symlinks() {
        let root = temp_dir("cache");
        let cache = root.join("cache");
        let outside = root.join("outside.txt");
        fs::write(&outside, b"keep-me").unwrap();

        let nested = cache.join("sub/deep");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("cookie.dat"), b"tracker").unwrap();
        let link = cache.join("escape-link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        wipe_cache_dir(&cache);
        assert!(cache.is_dir());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 0);
        // Target outside the cache directory must remain intact!
        assert_eq!(fs::read(&outside).unwrap(), b"keep-me");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parent_sandbox_status_flags_decode_accurately() {
        let all = ParentSandboxStatus::from_setup_bits(
            SETUP_BIT_PID_NS
                | SETUP_BIT_NON_ROOT
                | SETUP_BIT_LANDLOCK
                | SETUP_BIT_RLIMITS
                | SETUP_BIT_NO_NEW_PRIVS,
        );
        assert!(all.pid_ns && all.non_root && all.landlock && all.rlimits && all.no_new_privs);
        assert!(all.is_strong(EngineSandboxFlags::default()));

        let partial = ParentSandboxStatus::from_setup_bits(SETUP_BIT_NO_NEW_PRIVS);
        assert!(!partial.is_strong(EngineSandboxFlags::default()));
        assert!(partial.is_strong(EngineSandboxFlags {
            seccomp_active: true,
            non_root_uid: true,
            pid_ns_isolated: false,
        }));
    }
}
