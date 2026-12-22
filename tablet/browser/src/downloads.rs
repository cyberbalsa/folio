//! Trusted download broker for `folio-browser`.
//!
//! The sandboxed `netsurf-folio` engine has ZERO filesystem access to `/mnt/kindle-*`.
//! Downloads stream over `FOLIO_IPC_FD` (`EVT_DL_START`, `EVT_DL_DATA`, `EVT_DL_DONE`),
//! where this module sanitizes filenames, enforces a 64 MiB cap, writes atomically via
//! `<dest>.part`, and renames into `/mnt/kindle-downloads` on completion.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILENAME_BYTES: usize = 120;
const DEFAULT_DOWNLOAD_NAME: &str = "download.bin";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadEntry {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: SystemTime,
}

impl DownloadEntry {
    pub fn is_book_format(&self) -> bool {
        is_book_filename(&self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadOutcome {
    Saved {
        filename: String,
        #[allow(dead_code)]
        path: PathBuf,
        bytes: u64,
    },
    Failed {
        filename: String,
        reason: String,
    },
}

struct ActiveDownload {
    filename: String,
    dest_path: PathBuf,
    part_path: PathBuf,
    file: File,
    received: u64,
    total: u64,
}

pub fn downloads_dir() -> PathBuf {
    if let Some(override_dir) = env::var_os("FOLIO_DOWNLOADS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(override_dir);
    }
    let kindle = Path::new("/mnt/kindle-downloads");
    if kindle.is_dir() {
        return kindle.to_path_buf();
    }
    if env::var_os("XDG_CONFIG_HOME").is_some() || env::var_os("HOME").is_some() {
        return folio_core::config().join("folio/downloads");
    }
    PathBuf::from("/tmp/folio-downloads")
}

pub fn books_destination_dir() -> PathBuf {
    let kindle_books = Path::new("/mnt/kindle-books");
    if kindle_books.is_dir() {
        return kindle_books.to_path_buf();
    }
    folio_core::data().join("folio/books")
}

pub fn is_book_filename(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("epub")
                || ext.eq_ignore_ascii_case("pdf")
                || ext.eq_ignore_ascii_case("cbz")
                || ext.eq_ignore_ascii_case("txt")
        })
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * 1024;
    if bytes < KB {
        format!("{bytes} B")
    } else if bytes < MB {
        format!("{} KB", (bytes + KB / 2) / KB)
    } else {
        let tenths = (bytes * 10 + MB / 2) / MB;
        format!("{}.{} MB", tenths / 10, tenths % 10)
    }
}

/// Strictly sanitizes an untrusted suggested filename into a safe single path component.
pub fn sanitize_filename(raw: &str) -> String {
    // Take only the final non-empty path component across both POSIX and Windows separators.
    let tail = raw
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or("");

    let mut clean = String::with_capacity(tail.len().min(MAX_FILENAME_BYTES));
    for ch in tail.chars() {
        if ch == '\0' || ch.is_control() {
            continue;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ' ' | '-') {
            clean.push(ch);
        } else {
            clean.push('_');
        }
    }

    // Strip leading dots/spaces (blocks `.`, `..`, and dotfiles) and trailing dots/spaces.
    let trimmed = clean
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return DEFAULT_DOWNLOAD_NAME.to_string();
    }

    let truncated = if trimmed.len() <= MAX_FILENAME_BYTES {
        trimmed.to_string()
    } else {
        // Preserve a reasonable extension when truncating long names.
        let (stem, ext) = split_stem_ext(trimmed);
        if !ext.is_empty() && ext.len() < 20 && MAX_FILENAME_BYTES > ext.len() + 2 {
            let max_stem = MAX_FILENAME_BYTES - ext.len() - 1;
            let stem_cut = stem[..max_stem.min(stem.len())].trim_end_matches(['.', ' ']);
            if stem_cut.is_empty() {
                format!("download.{ext}")
            } else {
                format!("{stem_cut}.{ext}")
            }
        } else {
            trimmed[..MAX_FILENAME_BYTES]
                .trim_end_matches(['.', ' '])
                .to_string()
        }
    };

    if truncated.is_empty() || truncated == "." || truncated == ".." {
        DEFAULT_DOWNLOAD_NAME.to_string()
    } else {
        truncated
    }
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 => (stem, ext),
        _ => (name, ""),
    }
}

fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = OsString::from(dest.as_os_str());
    os.push(".part");
    PathBuf::from(os)
}

/// Chooses a collision-free destination path (`book.epub` -> `book-1.epub`, `book-2.epub`, ...).
pub fn unique_dest_path(dir: &Path, sanitized_name: &str) -> PathBuf {
    let initial = dir.join(sanitized_name);
    if !initial.exists() && !part_path_for(&initial).exists() {
        return initial;
    }
    let (stem, ext) = split_stem_ext(sanitized_name);
    for n in 1..=9999u32 {
        let candidate_name = if ext.is_empty() {
            format!("{stem}-{n}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let candidate = dir.join(candidate_name);
        if !candidate.exists() && !part_path_for(&candidate).exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}", std::process::id()))
}

pub struct DownloadManager {
    dir: PathBuf,
    active: HashMap<i32, ActiveDownload>,
}

impl DownloadManager {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            active: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn handle_start(
        &mut self,
        id: i32,
        total_bytes: u64,
        suggested_name: &str,
    ) -> Result<String> {
        if let Some(prev) = self.active.remove(&id) {
            drop(prev.file);
            let _ = fs::remove_file(&prev.part_path);
        }
        ensure!(
            total_bytes <= MAX_DOWNLOAD_BYTES,
            "Download exceeds 64 MiB limit ({})",
            format_bytes(total_bytes)
        );
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("create downloads dir {}", self.dir.display()))?;

        let sanitized = sanitize_filename(suggested_name);
        let dest_path = unique_dest_path(&self.dir, &sanitized);
        let final_name = dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(DEFAULT_DOWNLOAD_NAME)
            .to_string();
        let part_path = part_path_for(&dest_path);

        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part_path)
            .with_context(|| format!("create {}", part_path.display()))?;

        self.active.insert(
            id,
            ActiveDownload {
                filename: final_name.clone(),
                dest_path,
                part_path,
                file,
                received: 0,
                total: total_bytes,
            },
        );
        Ok(format!("Downloading {final_name}…"))
    }

    pub fn handle_data(&mut self, id: i32, chunk: &[u8]) -> Result<Option<String>> {
        let Some(entry) = self.active.get_mut(&id) else {
            return Ok(None);
        };
        let next_total = entry.received.saturating_add(chunk.len() as u64);
        if next_total > MAX_DOWNLOAD_BYTES {
            let aborted = self.active.remove(&id).expect("active download");
            drop(aborted.file);
            let _ = fs::remove_file(&aborted.part_path);
            bail!(
                "Download {} aborted: exceeded 64 MiB safety cap",
                aborted.filename
            );
        }
        if let Err(err) = entry.file.write_all(chunk) {
            let aborted = self.active.remove(&id).expect("active download");
            drop(aborted.file);
            let _ = fs::remove_file(&aborted.part_path);
            return Err(err).context("write download chunk");
        }
        entry.received = next_total;
        let label = if entry.total > 0 {
            format!(
                "Downloading {} ({} / {})…",
                entry.filename,
                format_bytes(entry.received),
                format_bytes(entry.total)
            )
        } else {
            format!(
                "Downloading {} ({})…",
                entry.filename,
                format_bytes(entry.received)
            )
        };
        Ok(Some(label))
    }

    pub fn handle_done(
        &mut self,
        id: i32,
        ok: bool,
        error: &str,
    ) -> Result<Option<DownloadOutcome>> {
        let Some(entry) = self.active.remove(&id) else {
            return Ok(None);
        };
        if !ok {
            drop(entry.file);
            let _ = fs::remove_file(&entry.part_path);
            let reason = if error.trim().is_empty() {
                "Download failed".to_string()
            } else {
                error.trim().to_string()
            };
            return Ok(Some(DownloadOutcome::Failed {
                filename: entry.filename,
                reason,
            }));
        }

        if let Err(err) = entry.file.sync_all() {
            drop(entry.file);
            let _ = fs::remove_file(&entry.part_path);
            return Err(err).context("sync downloaded file");
        }
        drop(entry.file);

        if let Err(err) = fs::rename(&entry.part_path, &entry.dest_path) {
            let _ = fs::remove_file(&entry.part_path);
            return Err(err).context("commit downloaded file");
        }
        Ok(Some(DownloadOutcome::Saved {
            filename: entry.filename,
            path: entry.dest_path,
            bytes: entry.received,
        }))
    }

    pub fn abort_all(&mut self) {
        for (_, entry) in self.active.drain() {
            drop(entry.file);
            let _ = fs::remove_file(&entry.part_path);
        }
    }

    pub fn list_downloads(&self) -> Vec<DownloadEntry> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(".part") || name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            out.push(DownloadEntry {
                name: name.to_string(),
                path,
                bytes: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
        out.sort_by(|a, b| {
            b.modified
                .cmp(&a.modified)
                .then_with(|| a.name.cmp(&b.name))
        });
        out
    }

    pub fn delete_download(&self, path: &Path) -> Result<()> {
        ensure!(
            path.parent() == Some(self.dir.as_path()),
            "Refusing to delete file outside downloads directory"
        );
        fs::remove_file(path).with_context(|| format!("delete {}", path.display()))?;
        Ok(())
    }
}

impl Drop for DownloadManager {
    fn drop(&mut self) {
        self.abort_all();
    }
}

pub fn save_to_books(src: &Path) -> Result<PathBuf> {
    save_to_books_in(src, &books_destination_dir())
}

pub fn save_to_books_in(src: &Path, books_dir: &Path) -> Result<PathBuf> {
    ensure!(src.is_file(), "Downloaded file not found");
    let raw_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(DEFAULT_DOWNLOAD_NAME);
    ensure!(is_book_filename(raw_name), "Unsupported book format");

    fs::create_dir_all(books_dir)
        .with_context(|| format!("create books dir {}", books_dir.display()))?;
    let safe = sanitize_filename(raw_name);
    let dest = unique_dest_path(books_dir, &safe);
    let part = part_path_for(&dest);

    let copy_res = fs::copy(src, &part);
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&part);
        return Err(err).context("copy file to books folder");
    }
    if let Err(err) = fs::rename(&part, &dest) {
        let _ = fs::remove_file(&part);
        return Err(err).context("finalize book copy");
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "folio-browser-dl-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitize_filename_blocks_traversal_and_unsafe_chars() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename(r"a/b\c.epub"), "c.epub");
        assert_eq!(sanitize_filename(".hidden"), "hidden");
        assert_eq!(sanitize_filename("..."), "download.bin");
        assert_eq!(sanitize_filename(""), "download.bin");
        assert_eq!(sanitize_filename("foo\0bar\n.pdf"), "foobar.pdf");
        assert_eq!(sanitize_filename("my:book*?.epub"), "my_book__.epub");

        let long_name = format!("{}.epub", "a".repeat(200));
        let clean = sanitize_filename(&long_name);
        assert!(clean.len() <= MAX_FILENAME_BYTES);
        assert!(clean.ends_with(".epub"));
    }

    #[test]
    fn unique_dest_path_deduplicates_collisions() {
        let dir = temp_dir("dedup");
        let first = unique_dest_path(&dir, "book.epub");
        assert_eq!(first, dir.join("book.epub"));
        fs::write(&first, b"one").unwrap();

        let second = unique_dest_path(&dir, "book.epub");
        assert_eq!(second, dir.join("book-1.epub"));
        fs::write(&second, b"two").unwrap();

        let third = unique_dest_path(&dir, "book.epub");
        assert_eq!(third, dir.join("book-2.epub"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_lifecycle_commits_atomically_and_cleans_errors() {
        let dir = temp_dir("lifecycle");
        let mut mgr = DownloadManager::new(dir.clone());

        // Successful download
        let status = mgr.handle_start(1, 11, "../../books/novel.epub").unwrap();
        assert!(status.contains("novel.epub"));
        assert!(dir.join("novel.epub.part").is_file());
        assert!(!dir.join("novel.epub").exists());

        mgr.handle_data(1, b"hello ").unwrap();
        mgr.handle_data(1, b"world").unwrap();
        let outcome = mgr.handle_done(1, true, "").unwrap().unwrap();
        assert_eq!(
            outcome,
            DownloadOutcome::Saved {
                filename: "novel.epub".into(),
                path: dir.join("novel.epub"),
                bytes: 11,
            }
        );
        assert!(!dir.join("novel.epub.part").exists());
        assert_eq!(fs::read(dir.join("novel.epub")).unwrap(), b"hello world");

        // Second download with same filename deduplicates to novel-1.epub
        mgr.handle_start(2, 3, "novel.epub").unwrap();
        mgr.handle_data(2, b"abc").unwrap();
        let outcome2 = mgr.handle_done(2, true, "").unwrap().unwrap();
        assert_eq!(
            outcome2,
            DownloadOutcome::Saved {
                filename: "novel-1.epub".into(),
                path: dir.join("novel-1.epub"),
                bytes: 3,
            }
        );

        // Failed download cleans up .part
        mgr.handle_start(3, 100, "broken.pdf").unwrap();
        mgr.handle_data(3, b"partial").unwrap();
        assert!(dir.join("broken.pdf.part").is_file());
        let failed = mgr.handle_done(3, false, "timeout").unwrap().unwrap();
        assert_eq!(
            failed,
            DownloadOutcome::Failed {
                filename: "broken.pdf".into(),
                reason: "timeout".into(),
            }
        );
        assert!(!dir.join("broken.pdf.part").exists());
        assert!(!dir.join("broken.pdf").exists());

        // Abort cleans up leftover .part
        mgr.handle_start(4, 50, "crashed.txt").unwrap();
        mgr.handle_data(4, b"123").unwrap();
        mgr.abort_all();
        assert!(!dir.join("crashed.txt.part").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_64mib_cap_and_copies_to_books() {
        let dir = temp_dir("cap");
        let books = temp_dir("books");
        let mut mgr = DownloadManager::new(dir.clone());

        // Reject declared size > 64 MiB immediately
        assert!(
            mgr.handle_start(1, MAX_DOWNLOAD_BYTES + 1, "huge.bin")
                .is_err()
        );

        // Reject streamed size > 64 MiB and clean up .part
        mgr.handle_start(2, 0, "stream.bin").unwrap();
        let chunk = vec![0u8; 1024 * 1024]; // 1 MiB
        for _ in 0..64 {
            mgr.handle_data(2, &chunk).unwrap();
        }
        assert!(mgr.handle_data(2, &[1u8]).is_err());
        assert!(!dir.join("stream.bin.part").exists());
        assert!(!dir.join("stream.bin").exists());

        // Save to books works and deduplicates
        let dl_book = dir.join("story.epub");
        fs::write(&dl_book, b"EPUBDATA").unwrap();
        let saved1 = save_to_books_in(&dl_book, &books).unwrap();
        assert_eq!(saved1, books.join("story.epub"));
        let saved2 = save_to_books_in(&dl_book, &books).unwrap();
        assert_eq!(saved2, books.join("story-1.epub"));

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&books);
    }
}
