//! Bookmark persistence and curated E Ink-friendly Start Page sites.
use anyhow::Result;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const DEFAULT_BOOKMARKS: &[(&str, &str)] = &[
    ("Wikipedia", "https://en.m.wikipedia.org"),
    ("DuckDuckGo Lite", "https://lite.duckduckgo.com/lite/"),
    ("Hacker News", "https://news.ycombinator.com"),
    ("NPR Text", "https://text.npr.org"),
    ("Standard Ebooks", "https://standardebooks.org"),
    ("Project Gutenberg", "https://www.gutenberg.org"),
    ("FrogFind", "http://frogfind.com"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
}

pub fn bookmarks_path() -> PathBuf {
    folio_core::config().join("folio/browser-bookmarks.txt")
}

pub fn default_bookmarks() -> Vec<Bookmark> {
    DEFAULT_BOOKMARKS
        .iter()
        .map(|(title, url)| Bookmark {
            title: (*title).to_string(),
            url: (*url).to_string(),
        })
        .collect()
}

fn is_supported_bookmark_url(url: &str) -> bool {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if let Some(r) = url.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    !rest.is_empty() && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn normalize_key(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

fn clean_title(title: &str, url: &str) -> String {
    let sanitized: String = title
        .chars()
        .map(|c| if c == '\t' || c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    if !collapsed.is_empty() {
        return collapsed;
    }
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("Bookmark")
        .to_string()
}

pub fn parse_bookmarks(raw: &str) -> Vec<Bookmark> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((title, url)) = trimmed.split_once('\t') else {
            continue;
        };
        let url = url.trim();
        if !is_supported_bookmark_url(url) {
            continue;
        }
        let key = normalize_key(url);
        if out.iter().any(|b: &Bookmark| normalize_key(&b.url) == key) {
            continue;
        }
        out.push(Bookmark {
            title: clean_title(title, url),
            url: url.to_string(),
        });
    }
    out
}

pub fn serialize_bookmarks(items: &[Bookmark]) -> String {
    let mut lines = Vec::with_capacity(items.len());
    for item in items {
        let url = item.url.trim();
        if !is_supported_bookmark_url(url) {
            continue;
        }
        let title = clean_title(&item.title, url);
        lines.push(format!("{title}\t{url}"));
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

pub fn load_bookmarks_from(path: &Path) -> Vec<Bookmark> {
    match fs::read_to_string(path) {
        Ok(raw) => parse_bookmarks(&raw),
        Err(_) => default_bookmarks(),
    }
}

pub fn load_bookmarks() -> Vec<Bookmark> {
    load_bookmarks_from(&bookmarks_path())
}

pub fn save_bookmarks_to(path: &Path, items: &[Bookmark]) -> Result<()> {
    folio_core::write_state(path, &serialize_bookmarks(items))
}

pub fn save_bookmarks(items: &[Bookmark]) -> Result<()> {
    save_bookmarks_to(&bookmarks_path(), items)
}

pub fn is_bookmarked(items: &[Bookmark], url: &str) -> bool {
    let key = normalize_key(url);
    !key.is_empty() && items.iter().any(|b| normalize_key(&b.url) == key)
}

/// Adds a bookmark if valid and not already present (deduplicated by URL).
/// If the URL already exists, updates its title and returns `false`.
pub fn add_bookmark(items: &mut Vec<Bookmark>, title: &str, url: &str) -> bool {
    let url = url.trim();
    if !is_supported_bookmark_url(url) {
        return false;
    }
    let clean = clean_title(title, url);
    let key = normalize_key(url);
    if let Some(existing) = items.iter_mut().find(|b| normalize_key(&b.url) == key) {
        existing.title = clean;
        return false;
    }
    items.push(Bookmark {
        title: clean,
        url: url.to_string(),
    });
    true
}

pub fn remove_bookmark(items: &mut Vec<Bookmark>, url: &str) -> bool {
    let key = normalize_key(url);
    let before = items.len();
    items.retain(|b| normalize_key(&b.url) != key);
    items.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_file(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "folio-browser-bm-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("browser-bookmarks.txt")
    }

    #[test]
    fn missing_file_seeds_curated_defaults() {
        let path = temp_file("seed");
        let items = load_bookmarks_from(&path);
        assert_eq!(items.len(), 7);
        assert_eq!(items[0].title, "Wikipedia");
        assert_eq!(items[0].url, "https://en.m.wikipedia.org");
        assert_eq!(items[6].title, "FrogFind");
        assert_eq!(items[6].url, "http://frogfind.com");
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn add_dedup_remove_and_persist_roundtrip() {
        let path = temp_file("roundtrip");
        let mut items = default_bookmarks();

        // Duplicate with/without trailing slash updates title without adding a duplicate
        assert!(!add_bookmark(
            &mut items,
            "Wikipedia Mobile",
            "https://en.m.wikipedia.org/"
        ));
        assert_eq!(items.len(), 7);
        assert_eq!(items[0].title, "Wikipedia Mobile");

        // Adding a new valid bookmark succeeds and strips tabs/newlines from title
        assert!(add_bookmark(
            &mut items,
            "Rust\tDocs\n",
            "https://doc.rust-lang.org"
        ));
        assert_eq!(items.len(), 8);
        assert_eq!(items[7].title, "Rust Docs");
        assert!(is_bookmarked(&items, "https://doc.rust-lang.org/"));

        // Invalid schemes rejected
        assert!(!add_bookmark(&mut items, "Bad", "file:///etc/passwd"));
        assert!(!add_bookmark(&mut items, "JS", "javascript:alert(1)"));
        assert_eq!(items.len(), 8);

        // Persist and reload
        save_bookmarks_to(&path, &items).unwrap();
        let reloaded = load_bookmarks_from(&path);
        assert_eq!(reloaded, items);

        // Remove
        assert!(remove_bookmark(&mut items, "https://doc.rust-lang.org"));
        assert!(!is_bookmarked(&items, "https://doc.rust-lang.org"));
        assert!(!remove_bookmark(&mut items, "https://nonexistent.invalid"));

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
