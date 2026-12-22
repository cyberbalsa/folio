//! Wireless OPDS e-book catalog browser and one-tap EPUB downloader for Folio.
use anyhow::{Context, Result, ensure};
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Event, Font, FrameType},
    frame::Frame,
    input::Input,
    prelude::*,
    window::Window,
};
use folio_eink_client::Intent;
use folio_protocol::{Command, send};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process, thread,
};

const APP_W: i32 = 758;
const APP_H: i32 = 888;
const ITEMS_PER_PAGE: usize = 6;
const CA_CERTS_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";

const BUILTIN_CATALOGS: &[(&str, &str)] = &[
    ("Standard Ebooks", "https://standardebooks.org/feeds/opds"),
    ("Project Gutenberg", "https://m.gutenberg.org/ebooks.opds/"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct CatalogItem {
    name: String,
    url: String,
    builtin: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OpdsEntry {
    title: String,
    author: String,
    summary: String,
    subsection_url: Option<String>,
    epub_url: Option<String>,
}

impl OpdsEntry {
    fn is_book(&self) -> bool {
        self.epub_url.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OpdsFeed {
    url: String,
    title: String,
    entries: Vec<OpdsEntry>,
    next_url: Option<String>,
}

#[derive(Clone)]
struct NavFrame {
    feed: OpdsFeed,
    page: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DownloadState {
    Idle,
    Downloading,
    Downloaded(PathBuf),
    Failed(String),
}

#[derive(Clone)]
enum Action {
    ShowCatalogs(usize),
    ShowAddCatalog,
    SubmitAddCatalog(String, String),
    RemoveCatalog(usize),
    ToggleKeys,
    OpenFeed {
        title: String,
        url: String,
        push_current: bool,
    },
    FeedLoaded {
        request_id: u64,
        result: std::result::Result<OpdsFeed, String>,
    },
    FeedPage(usize),
    Back,
    OpenBook(usize),
    DownloadBook,
    DownloadFinished {
        request_id: u64,
        result: std::result::Result<PathBuf, String>,
    },
    OpenInReader(PathBuf),
}

enum View {
    Catalogs {
        page: usize,
    },
    AddCatalog,
    Loading {
        request_id: u64,
    },
    Feed {
        feed: OpdsFeed,
        page: usize,
    },
    BookDetail {
        feed: OpdsFeed,
        page: usize,
        entry_index: usize,
        download: DownloadState,
        download_id: u64,
    },
}

fn is_valid_http_url(url: &str) -> bool {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if let Some(r) = url.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    if rest.is_empty()
        || url
            .chars()
            .any(|c| c.is_ascii_whitespace() || c.is_control())
    {
        return false;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
}

fn default_catalog_name(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("Custom Catalog");
    let clean = host.trim_start_matches("www.");
    if clean.is_empty() {
        "Custom Catalog".into()
    } else {
        clean.to_string()
    }
}

fn custom_catalogs_path() -> PathBuf {
    folio_core::config().join("folio/opds-catalogs")
}

fn parse_custom_catalogs(raw: &str) -> Vec<CatalogItem> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((name, url)) = trimmed.split_once('|') else {
            continue;
        };
        let name = name.trim();
        let url = url.trim();
        if !name.is_empty() && is_valid_http_url(url) {
            out.push(CatalogItem {
                name: name.to_string(),
                url: url.to_string(),
                builtin: false,
            });
        }
    }
    out
}

fn serialize_custom_catalogs(items: &[CatalogItem]) -> String {
    let mut lines = Vec::new();
    for item in items.iter().filter(|c| !c.builtin) {
        let name = item.name.replace(['|', '\r', '\n'], " ");
        let url = item.url.replace(['|', '\r', '\n'], "");
        let name = name.trim();
        let url = url.trim();
        if !name.is_empty() && is_valid_http_url(url) {
            lines.push(format!("{name}|{url}"));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

fn load_catalogs() -> Vec<CatalogItem> {
    let mut all: Vec<CatalogItem> = BUILTIN_CATALOGS
        .iter()
        .map(|(name, url)| CatalogItem {
            name: (*name).to_string(),
            url: (*url).to_string(),
            builtin: true,
        })
        .collect();
    if let Ok(raw) = fs::read_to_string(custom_catalogs_path()) {
        all.extend(parse_custom_catalogs(&raw));
    }
    all
}

fn save_custom_catalogs(items: &[CatalogItem]) -> Result<()> {
    let text = serialize_custom_catalogs(items);
    folio_core::write_state(&custom_catalogs_path(), &text)
}

fn unescape_xml(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest.find(';') else {
            out.push_str(rest);
            return out;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn normalize_url_path(path: &str) -> String {
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return "/".into();
    }
    let mut out = String::with_capacity(path.len() + 1);
    for seg in segments {
        out.push('/');
        out.push_str(seg);
    }
    if trailing_slash {
        out.push('/');
    }
    out
}

fn resolve_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.is_empty() {
        return base.trim().to_string();
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    let Some((scheme, rest)) = base.trim().split_once("://") else {
        return href.to_string();
    };
    if href.starts_with("//") {
        return format!("{scheme}:{href}");
    }
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let base_tail = &rest[auth_end..];
    let base_path = base_tail.split(['?', '#']).next().unwrap_or("");

    if href.starts_with('?') {
        let path_part = if base_path.is_empty() { "/" } else { base_path };
        return format!("{scheme}://{authority}{path_part}{href}");
    }
    if href.starts_with('#') {
        let without_frag = base.trim().split('#').next().unwrap_or(base.trim());
        return format!("{without_frag}{href}");
    }

    let suffix_pos = href.find(['?', '#']).unwrap_or(href.len());
    let href_path = &href[..suffix_pos];
    let href_suffix = &href[suffix_pos..];

    let combined = if href_path.starts_with('/') {
        href_path.to_string()
    } else {
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        format!("{dir}{href_path}")
    };
    let normalized = normalize_url_path(&combined);
    format!("{scheme}://{authority}{normalized}{href_suffix}")
}

fn sanitize_epub_filename(title: &str) -> String {
    let trimmed = title.trim();
    let bytes = trimmed.as_bytes();
    let stripped = if bytes.len() >= 5 && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b".epub") {
        &trimmed[..bytes.len() - 5]
    } else {
        trimmed
    };

    let mut stem = String::new();
    let mut prev_sep = false;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            stem.push(ch);
            prev_sep = false;
        } else if matches!(ch, ' ' | '_' | '-' | '.' | '/' | '\\' | ':') {
            let mapped = if ch == '-' { '-' } else { '_' };
            if !stem.is_empty() && !prev_sep {
                stem.push(mapped);
                prev_sep = true;
            }
        } else if !ch.is_ascii() && ch.is_alphanumeric() {
            stem.push(ch);
            prev_sep = false;
        }
        if stem.chars().count() >= 80 {
            break;
        }
    }
    let clean = stem.trim_matches(['_', '-', '.']);
    if clean.is_empty() {
        "book.epub".into()
    } else {
        format!("{clean}.epub")
    }
}

fn strip_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<'
            && chars
                .peek()
                .is_some_and(|next| next.is_ascii_alphabetic() || matches!(next, '/' | '!'))
        {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            for inner in chars.by_ref() {
                if inner == '>' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    collapse_whitespace(&unescape_xml(&out))
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

#[derive(Debug)]
enum XmlToken {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    End,
    Text(String),
}

fn parse_attributes(raw: &str) -> Vec<(String, String)> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut attrs = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let key = raw[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let slice = &raw[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            unescape_xml(slice)
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            unescape_xml(&raw[val_start..i])
        };
        attrs.push((key, val));
    }
    attrs
}

fn find_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn tokenize_xml(xml: &str) -> Vec<XmlToken> {
    let mut tokens = Vec::new();
    let mut pos = 0;
    let len = xml.len();
    while pos < len {
        let rest = &xml[pos..];
        let Some(lt_rel) = rest.find('<') else {
            let text = unescape_xml(rest);
            if !text.is_empty() {
                tokens.push(XmlToken::Text(text));
            }
            break;
        };
        if lt_rel > 0 {
            let text = unescape_xml(&rest[..lt_rel]);
            if !text.is_empty() {
                tokens.push(XmlToken::Text(text));
            }
        }
        let tag_start = pos + lt_rel;
        let from_tag = &xml[tag_start..];
        if from_tag.starts_with("<!--") {
            if let Some(end) = from_tag.find("-->") {
                pos = tag_start + end + 3;
            } else {
                break;
            }
            continue;
        }
        if from_tag.starts_with("<![CDATA[") {
            if let Some(end) = from_tag.find("]]>") {
                let cdata = &from_tag[9..end];
                if !cdata.is_empty() {
                    tokens.push(XmlToken::Text(cdata.to_string()));
                }
                pos = tag_start + end + 3;
            } else {
                break;
            }
            continue;
        }
        if from_tag.starts_with("<?") {
            if let Some(end) = from_tag.find("?>") {
                pos = tag_start + end + 2;
            } else {
                break;
            }
            continue;
        }
        let Some(gt) = find_tag_end(xml, tag_start + 1) else {
            break;
        };
        let inside = xml[tag_start + 1..gt].trim();
        pos = gt + 1;

        if inside.is_empty() || inside.starts_with('!') {
            continue;
        }
        if let Some(end_name) = inside.strip_prefix('/') {
            if end_name.split_whitespace().next().is_some() {
                tokens.push(XmlToken::End);
            }
            continue;
        }

        let (body, self_closing) = match inside.strip_suffix('/') {
            Some(trimmed) => (trimmed.trim_end(), true),
            None => (inside, false),
        };
        let name_end = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let name = body[..name_end].to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let attrs = parse_attributes(&body[name_end..]);
        tokens.push(XmlToken::Start {
            name,
            attrs,
            self_closing,
        });
    }
    tokens
}

fn attr_value<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| local_name(k) == key)
        .map(|(_, v)| v.as_str())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureField {
    FeedTitle,
    EntryTitle,
    AuthorName,
    Summary,
    Content,
}

#[derive(Default)]
struct EntryBuilder {
    title: String,
    authors: Vec<String>,
    summary: String,
    content: String,
    epub: Option<(String, u8)>,
    subsection: Option<(String, u8)>,
}

impl EntryBuilder {
    fn consider_link(&mut self, attrs: &[(String, String)], base_url: &str) {
        let Some(href) = attr_value(attrs, "href").map(str::trim) else {
            return;
        };
        if href.is_empty() {
            return;
        }
        let resolved = resolve_url(base_url, href);
        if !is_valid_http_url(&resolved) {
            return;
        }
        let link_type = attr_value(attrs, "type").unwrap_or("").to_ascii_lowercase();
        let rel = attr_value(attrs, "rel").unwrap_or("").to_ascii_lowercase();

        if link_type.contains("application/epub+zip") {
            let mut score: u8 = 1;
            if rel.contains("acquisition") {
                score += 2;
            }
            if !resolved.to_ascii_lowercase().contains("kepub") {
                score += 4;
            }
            if self.epub.as_ref().is_none_or(|(_, s)| score > *s) {
                self.epub = Some((resolved, score));
            }
            return;
        }

        let ignored_rel = rel.split_whitespace().any(|r| {
            matches!(
                r,
                "self"
                    | "start"
                    | "up"
                    | "search"
                    | "next"
                    | "previous"
                    | "first"
                    | "last"
                    | "http://opds-spec.org/image"
                    | "http://opds-spec.org/image/thumbnail"
                    | "http://opds-spec.org/shelf"
            )
        });
        if ignored_rel {
            return;
        }

        let is_subsection = rel.contains("subsection")
            || rel.contains("opds-spec.org/sort")
            || rel.contains("opds-spec.org/facet")
            || rel.contains("opds-spec.org/crawlable")
            || link_type.contains("application/atom+xml");
        if is_subsection {
            let mut score: u8 = 1;
            if rel.contains("subsection") {
                score += 4;
            }
            if link_type.contains("opds-catalog") {
                score += 2;
            }
            if self.subsection.as_ref().is_none_or(|(_, s)| score > *s) {
                self.subsection = Some((resolved, score));
            }
        }
    }

    fn finish(self) -> Option<OpdsEntry> {
        let title = collapse_whitespace(&self.title);
        if title.is_empty() && self.epub.is_none() && self.subsection.is_none() {
            return None;
        }
        let title = if title.is_empty() {
            "Untitled".into()
        } else {
            title
        };
        let mut authors = Vec::new();
        for a in self.authors {
            let clean = collapse_whitespace(&a);
            if !clean.is_empty() && !authors.contains(&clean) {
                authors.push(clean);
            }
        }
        let raw_summary = if !self.summary.trim().is_empty() {
            &self.summary
        } else {
            &self.content
        };
        let summary = strip_html_tags(raw_summary);
        Some(OpdsEntry {
            title,
            author: authors.join(", "),
            summary,
            subsection_url: self.subsection.map(|(u, _)| u),
            epub_url: self.epub.map(|(u, _)| u),
        })
    }
}

fn parse_opds_feed(xml: &str, base_url: &str) -> OpdsFeed {
    let tokens = tokenize_xml(xml);
    let mut feed_title = String::new();
    let mut next_url: Option<String> = None;
    let mut entries = Vec::new();

    let mut depth: usize = 0;
    let mut entry_depth: Option<usize> = None;
    let mut author_depth: Option<usize> = None;
    let mut capture: Option<(CaptureField, usize)> = None;
    let mut current_entry: Option<EntryBuilder> = None;
    let mut text_buf = String::new();

    for token in tokens {
        match token {
            XmlToken::Start {
                name,
                attrs,
                self_closing,
            } => {
                let local = local_name(&name);
                let elem_depth = depth + 1;
                if !self_closing {
                    depth = elem_depth;
                }

                if entry_depth.is_none() {
                    if local == "entry" && !self_closing {
                        entry_depth = Some(elem_depth);
                        current_entry = Some(EntryBuilder::default());
                    } else if local == "title" && !self_closing && feed_title.is_empty() {
                        capture = Some((CaptureField::FeedTitle, elem_depth));
                        text_buf.clear();
                    } else if local == "link"
                        && let Some(rel) = attr_value(&attrs, "rel")
                        && rel
                            .split_whitespace()
                            .any(|r| r.eq_ignore_ascii_case("next"))
                        && let Some(href) = attr_value(&attrs, "href")
                    {
                        let resolved = resolve_url(base_url, href);
                        if is_valid_http_url(&resolved) {
                            next_url = Some(resolved);
                        }
                    }
                } else if capture.is_some() {
                    if matches!(local, "p" | "br" | "div" | "li") && !text_buf.ends_with(' ') {
                        text_buf.push(' ');
                    }
                } else if local == "author" && !self_closing {
                    author_depth = Some(elem_depth);
                } else if local == "link" {
                    if let Some(entry) = current_entry.as_mut() {
                        entry.consider_link(&attrs, base_url);
                    }
                } else if !self_closing {
                    if author_depth.is_some() && local == "name" {
                        capture = Some((CaptureField::AuthorName, elem_depth));
                        text_buf.clear();
                    } else if author_depth.is_none() {
                        match local {
                            "title" => {
                                capture = Some((CaptureField::EntryTitle, elem_depth));
                                text_buf.clear();
                            }
                            "creator" => {
                                capture = Some((CaptureField::AuthorName, elem_depth));
                                text_buf.clear();
                            }
                            "summary" => {
                                capture = Some((CaptureField::Summary, elem_depth));
                                text_buf.clear();
                            }
                            "content" => {
                                capture = Some((CaptureField::Content, elem_depth));
                                text_buf.clear();
                            }
                            _ => {}
                        }
                    }
                }
            }
            XmlToken::Text(t) => {
                if capture.is_some() {
                    text_buf.push_str(&t);
                }
            }
            XmlToken::End => {
                if let Some((field, cap_depth)) = capture
                    && depth == cap_depth
                {
                    let collected = std::mem::take(&mut text_buf);
                    match field {
                        CaptureField::FeedTitle => feed_title = collapse_whitespace(&collected),
                        CaptureField::EntryTitle => {
                            if let Some(entry) = current_entry.as_mut()
                                && entry.title.is_empty()
                            {
                                entry.title = collected;
                            }
                        }
                        CaptureField::AuthorName => {
                            if let Some(entry) = current_entry.as_mut() {
                                entry.authors.push(collected);
                            }
                        }
                        CaptureField::Summary => {
                            if let Some(entry) = current_entry.as_mut()
                                && entry.summary.is_empty()
                            {
                                entry.summary = collected;
                            }
                        }
                        CaptureField::Content => {
                            if let Some(entry) = current_entry.as_mut()
                                && entry.content.is_empty()
                            {
                                entry.content = collected;
                            }
                        }
                    }
                    capture = None;
                }
                if author_depth == Some(depth) {
                    author_depth = None;
                }
                if entry_depth == Some(depth) {
                    if let Some(entry) = current_entry.take().and_then(EntryBuilder::finish) {
                        entries.push(entry);
                    }
                    entry_depth = None;
                }
                depth = depth.saturating_sub(1);
            }
        }
    }

    if feed_title.is_empty() {
        feed_title = default_catalog_name(base_url);
    }

    OpdsFeed {
        url: base_url.to_string(),
        title: feed_title,
        entries,
        next_url,
    }
}

fn wget_command() -> process::Command {
    let mut cmd = process::Command::new("wget");
    if Path::new(CA_CERTS_PATH).is_file() {
        cmd.env("SSL_CERT_FILE", CA_CERTS_PATH);
    }
    cmd
}

fn fetch_feed(url: &str) -> Result<OpdsFeed> {
    ensure!(
        is_valid_http_url(url),
        "URL must start with http:// or https://"
    );
    let output = wget_command()
        .args(["-qO-", "-T", "20", url])
        .output()
        .context("Could not run wget")?;
    ensure!(
        output.status.success(),
        "Could not fetch feed (check Wi-Fi or URL)"
    );
    ensure!(!output.stdout.is_empty(), "Server returned an empty feed");
    let xml = String::from_utf8_lossy(&output.stdout);
    Ok(parse_opds_feed(&xml, url))
}

fn is_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".folio-opds-probe-{}", process::id()));
    let _ = fs::remove_file(&probe);
    if OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok()
    {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

fn books_download_dir() -> PathBuf {
    let kindle_books = Path::new("/mnt/kindle-books");
    if is_dir_writable(kindle_books) {
        kindle_books.to_path_buf()
    } else {
        folio_core::data().join("folio/books")
    }
}

fn download_epub(url: &str, title: &str) -> Result<PathBuf> {
    ensure!(is_valid_http_url(url), "Invalid EPUB download URL");
    let dir = books_download_dir();
    fs::create_dir_all(&dir).context("Could not create books folder")?;
    let filename = sanitize_epub_filename(title);
    let dest = dir.join(&filename);
    let tmp = dir.join(format!(".{filename}.part.{}", process::id()));
    let _ = fs::remove_file(&tmp);

    let status = wget_command()
        .arg("-qO")
        .arg(&tmp)
        .args(["-T", "60", url])
        .status()
        .context("Could not run wget")?;
    if !status.success() {
        let _ = fs::remove_file(&tmp);
        anyhow::bail!("EPUB download failed (check Wi-Fi)");
    }
    let size = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        let _ = fs::remove_file(&tmp);
        anyhow::bail!("Downloaded EPUB file was empty");
    }
    fs::rename(&tmp, &dest).context("Could not save downloaded EPUB")?;
    Ok(dest)
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    if bold {
        f.set_label_font(Font::HelveticaBold);
    }
    f.set_align(Align::Left | Align::Inside | Align::Wrap | Align::Clip);
    f
}

fn button(x: i32, y: i32, w: i32, h: i32, text: &str, primary: bool) -> Button {
    let mut b = Button::new(x, y, w, h, None);
    b.set_label(text);
    b.set_label_size(22);
    b.set_frame(FrameType::BorderBox);
    b.clear_visible_focus();
    if primary {
        b.set_color(Color::Black);
        b.set_label_color(Color::White);
    } else {
        b.set_color(Color::White);
    }
    b
}

fn set_intent(w: &Window, intent: Intent) {
    if let Err(e) = folio_eink_client::hint(w, intent, None, false) {
        eprintln!("Optional e-paper hints unavailable: {e}");
    }
}

fn paint_catalogs(
    w: &mut Window,
    catalogs: &[CatalogItem],
    page: usize,
    status: &str,
    s: app::Sender<Action>,
) {
    w.clear();
    w.begin();

    label(42, 20, 290, 76, "Catalog", 44, true);
    let mut add_btn = button(342, 24, 204, 68, "+ Add URL", true);
    add_btn.set_label_size(21);
    add_btn.emit(s, Action::ShowAddCatalog);
    button(558, 24, 156, 68, "Done", false).set_callback(|_| app::quit());

    let start = page * ITEMS_PER_PAGE;
    for (i, cat) in catalogs.iter().skip(start).take(ITEMS_PER_PAGE).enumerate() {
        let y = 118 + i as i32 * 106;
        let row_w = if cat.builtin { 672 } else { 544 };
        let mut open = button(42, y, row_w, 94, "", false);
        open.draw(move |b| {
            use fltk::draw::*;
            set_draw_color(Color::White);
            draw_rectf(b.x(), b.y(), b.w(), b.h());
            set_draw_color(Color::Black);
            draw_rect(b.x(), b.y(), b.w(), b.h());
        });
        open.emit(
            s,
            Action::OpenFeed {
                title: cat.name.clone(),
                url: cat.url.clone(),
                push_current: false,
            },
        );
        let text_w = row_w - 30;
        let max_title = if cat.builtin { 34 } else { 26 };
        let max_url = if cat.builtin { 54 } else { 42 };
        label(
            58,
            y + 10,
            text_w,
            38,
            &truncate(&cat.name, max_title),
            26,
            true,
        );
        label(
            58,
            y + 50,
            text_w,
            34,
            &truncate(&cat.url, max_url),
            19,
            false,
        );

        if !cat.builtin {
            let mut rem = button(596, y, 118, 94, "Remove", false);
            rem.set_label_size(20);
            rem.emit(s, Action::RemoveCatalog(start + i));
        }
    }

    let pages = catalogs.len().div_ceil(ITEMS_PER_PAGE).max(1);
    if pages > 1 {
        if page > 0 {
            button(42, 768, 178, 66, "Previous", false).emit(s, Action::ShowCatalogs(page - 1));
        }
        let mut counter = Frame::new(240, 768, 278, 66, None);
        counter.set_label(&format!("Page {}  /  {}", page + 1, pages));
        counter.set_label_size(22);
        counter.set_label_font(Font::HelveticaBold);
        if page + 1 < pages {
            button(536, 768, 178, 66, "Next", false).emit(s, Action::ShowCatalogs(page + 1));
        }
    }

    if !status.is_empty() {
        label(42, 836, 672, 42, status, 20, true);
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn paint_add_catalog(
    w: &mut Window,
    name_draft: &str,
    url_draft: &str,
    error: &str,
    s: app::Sender<Action>,
) {
    w.clear();
    w.begin();

    label(42, 20, 480, 76, "Add OPDS URL", 40, true);
    button(558, 24, 156, 68, "Cancel", false).emit(s, Action::ShowCatalogs(0));

    label(42, 130, 672, 40, "Catalog name (optional)", 22, true);
    let mut name_input = Input::new(42, 176, 672, 62, None);
    name_input.set_frame(FrameType::BorderBox);
    name_input.set_text_size(23);
    if !name_draft.is_empty() {
        name_input.set_value(name_draft);
    }
    name_input.handle(|_, ev| {
        if ev == Event::Push {
            let _ = send(&Command::Input(true));
        }
        false
    });

    label(
        42,
        260,
        672,
        40,
        "OPDS feed URL (http:// or https://)",
        22,
        true,
    );
    let mut url_input = Input::new(42, 306, 672, 62, None);
    url_input.set_frame(FrameType::BorderBox);
    url_input.set_text_size(23);
    url_input.set_value(if url_draft.is_empty() {
        "https://"
    } else {
        url_draft
    });
    url_input.handle(|_, ev| {
        if ev == Event::Push {
            let _ = send(&Command::Input(true));
        }
        false
    });

    let mut url_focus = url_input.clone();
    let mut save_btn = button(42, 396, 446, 72, "Add & Open Catalog", true);
    save_btn.set_label_size(22);
    save_btn.set_callback(move |_| {
        s.send(Action::SubmitAddCatalog(
            name_input.value(),
            url_input.value(),
        ));
    });

    let mut keys_btn = button(502, 396, 212, 72, "Keyboard", false);
    keys_btn.set_label_size(21);
    keys_btn.emit(s, Action::ToggleKeys);

    if !error.is_empty() {
        label(42, 490, 672, 60, error, 21, true);
    } else {
        label(
            42,
            490,
            672,
            80,
            "Enter an OPDS Atom feed address from Calibre, Kavita, Standard Ebooks, or another library.",
            20,
            false,
        );
    }

    w.end();
    w.redraw();
    let _ = url_focus.take_focus();
    let _ = send(&Command::Input(true));
    set_intent(w, Intent::Typing);
}

fn paint_loading(w: &mut Window, title: &str, url: &str, s: app::Sender<Action>) {
    w.clear();
    w.begin();

    label(42, 20, 380, 76, &truncate(title, 18), 34, true);
    let mut back_btn = button(430, 24, 128, 68, "Back", false);
    back_btn.set_label_size(21);
    back_btn.emit(s, Action::Back);
    let mut cat_btn = button(570, 24, 144, 68, "Catalogs", false);
    cat_btn.set_label_size(21);
    cat_btn.emit(s, Action::ShowCatalogs(0));

    label(42, 240, 672, 56, "Loading catalog…", 32, true);
    label(42, 308, 672, 72, &truncate(url, 86), 20, false);
    button(42, 420, 240, 72, "Cancel", false).emit(s, Action::Back);

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn paint_feed(w: &mut Window, feed: &OpdsFeed, page: usize, status: &str, s: app::Sender<Action>) {
    w.clear();
    w.begin();

    label(42, 20, 378, 76, &truncate(&feed.title, 19), 32, true);
    let mut back_btn = button(430, 24, 128, 68, "Back", false);
    back_btn.set_label_size(21);
    back_btn.emit(s, Action::Back);
    let mut cat_btn = button(570, 24, 144, 68, "Catalogs", false);
    cat_btn.set_label_size(21);
    cat_btn.emit(s, Action::ShowCatalogs(0));

    if feed.entries.is_empty() {
        label(
            42,
            180,
            672,
            120,
            &format!("No entries were found in {}.", truncate(&feed.url, 60)),
            24,
            false,
        );
    } else {
        let start = page * ITEMS_PER_PAGE;
        for (i, entry) in feed
            .entries
            .iter()
            .skip(start)
            .take(ITEMS_PER_PAGE)
            .enumerate()
        {
            let y = 118 + i as i32 * 106;
            let idx = start + i;
            let mut row = button(42, y, 672, 94, "", false);
            row.draw(move |b| {
                use fltk::draw::*;
                set_draw_color(Color::White);
                draw_rectf(b.x(), b.y(), b.w(), b.h());
                set_draw_color(Color::Black);
                draw_rect(b.x(), b.y(), b.w(), b.h());
            });

            if entry.is_book() {
                row.emit(s, Action::OpenBook(idx));
            } else if let Some(url) = entry.subsection_url.clone() {
                row.emit(
                    s,
                    Action::OpenFeed {
                        title: entry.title.clone(),
                        url,
                        push_current: true,
                    },
                );
            } else {
                row.emit(s, Action::OpenBook(idx));
            }

            let badge = if entry.is_book() { "EPUB" } else { "›" };
            let subtitle = if !entry.author.is_empty() {
                truncate(&entry.author, 44)
            } else if !entry.summary.is_empty() {
                truncate(&entry.summary, 44)
            } else if entry.is_book() {
                "Tap for book details".into()
            } else {
                "Open section".into()
            };

            label(58, y + 10, 554, 38, &truncate(&entry.title, 31), 25, true);
            label(58, y + 50, 554, 34, &subtitle, 19, false);

            let mut right = Frame::new(618, y + 10, 84, 74, None);
            right.set_label(badge);
            right.set_label_size(if entry.is_book() { 18 } else { 32 });
            right.set_label_font(Font::HelveticaBold);
            right.set_align(Align::Center | Align::Inside);
        }

        let pages = feed.entries.len().div_ceil(ITEMS_PER_PAGE).max(1);
        if page > 0 {
            button(42, 768, 178, 66, "Previous", false).emit(s, Action::FeedPage(page - 1));
        }
        if pages > 1 || feed.next_url.is_some() {
            let mut counter = Frame::new(236, 768, 286, 66, None);
            counter.set_label(&format!("Page {}  /  {}", page + 1, pages));
            counter.set_label_size(22);
            counter.set_label_font(Font::HelveticaBold);
        }
        if page + 1 < pages {
            button(536, 768, 178, 66, "Next", false).emit(s, Action::FeedPage(page + 1));
        } else if let Some(next_url) = feed.next_url.clone() {
            button(536, 768, 178, 66, "Next Page", true).emit(
                s,
                Action::OpenFeed {
                    title: feed.title.clone(),
                    url: next_url,
                    push_current: true,
                },
            );
        }
    }

    if !status.is_empty() {
        label(42, 836, 672, 42, status, 20, true);
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn paint_book_detail(
    w: &mut Window,
    entry: &OpdsEntry,
    download: &DownloadState,
    s: app::Sender<Action>,
) {
    w.clear();
    w.begin();

    label(42, 20, 378, 76, "Book Details", 36, true);
    let mut back_btn = button(430, 24, 128, 68, "Back", false);
    back_btn.set_label_size(21);
    back_btn.emit(s, Action::Back);
    let mut cat_btn = button(570, 24, 144, 68, "Catalogs", false);
    cat_btn.set_label_size(21);
    cat_btn.emit(s, Action::ShowCatalogs(0));

    label(42, 122, 672, 92, &truncate(&entry.title, 78), 30, true);

    let author_text = if entry.author.is_empty() {
        "Unknown author".into()
    } else {
        format!("By {}", truncate(&entry.author, 56))
    };
    label(42, 222, 672, 44, &author_text, 23, false);

    let mut summary_box = Frame::new(42, 280, 672, 340, None);
    summary_box.set_frame(FrameType::BorderBox);
    summary_box.set_color(Color::White);
    let summary_text = if entry.summary.is_empty() {
        "No summary available for this book.".into()
    } else {
        truncate(&entry.summary, 420)
    };
    let mut summary_lbl = label(58, 294, 640, 312, &summary_text, 21, false);
    summary_lbl.set_align(Align::Left | Align::Top | Align::Inside | Align::Wrap | Align::Clip);

    match download {
        DownloadState::Idle => {
            if entry.epub_url.is_some() {
                button(42, 650, 672, 82, "Download EPUB", true).emit(s, Action::DownloadBook);
            } else {
                label(
                    42,
                    650,
                    672,
                    64,
                    "No EPUB download link is available for this entry.",
                    22,
                    true,
                );
            }
            button(42, 748, 672, 72, "Back to Catalog", false).emit(s, Action::Back);
        }
        DownloadState::Downloading => {
            label(42, 656, 672, 56, "Downloading EPUB…", 28, true);
            label(
                42,
                716,
                672,
                44,
                "Please wait while the book is saved to your Folio library.",
                20,
                false,
            );
        }
        DownloadState::Downloaded(path) => {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            label(
                42,
                634,
                672,
                40,
                &format!("Saved: {}", truncate(&file_name, 46)),
                21,
                true,
            );
            button(42, 682, 672, 80, "Open in Reader", true)
                .emit(s, Action::OpenInReader(path.clone()));
            button(42, 774, 672, 68, "Back to Catalog", false).emit(s, Action::Back);
        }
        DownloadState::Failed(err) => {
            label(42, 634, 672, 48, &truncate(err, 64), 20, true);
            button(42, 692, 672, 76, "Retry Download", true).emit(s, Action::DownloadBook);
            button(42, 780, 672, 66, "Back to Catalog", false).emit(s, Action::Back);
        }
    }

    w.end();
    w.redraw();
    set_intent(w, Intent::Automatic);
    let _ = send(&Command::Input(false));
}

fn spawn_fetch(url: String, request_id: u64, s: app::Sender<Action>) {
    thread::spawn(move || {
        let result = fetch_feed(&url).map_err(|e| e.to_string());
        s.send(Action::FeedLoaded { request_id, result });
    });
}

fn spawn_download(url: String, title: String, request_id: u64, s: app::Sender<Action>) {
    thread::spawn(move || {
        let result = download_epub(&url, &title).map_err(|e| e.to_string());
        s.send(Action::DownloadFinished { request_id, result });
    });
}

fn main() -> Result<()> {
    let application = app::App::default();
    app::background(255, 255, 255);
    let (s, r) = app::channel::<Action>();

    let mut w = Window::new(0, 0, APP_W, APP_H, "Catalog");
    w.set_xclass("org.folio.opds");
    w.set_border(false);
    w.set_color(Color::White);
    w.end();
    w.show();

    let mut catalogs = load_catalogs();
    let mut nav_stack: Vec<NavFrame> = Vec::new();
    let mut next_request_id: u64 = 1;
    let mut view = View::Catalogs { page: 0 };
    paint_catalogs(&mut w, &catalogs, 0, "", s);

    while application.wait() {
        if let Some(action) = r.recv() {
            match action {
                Action::ShowCatalogs(page) => {
                    nav_stack.clear();
                    let max_page = catalogs.len().saturating_sub(1) / ITEMS_PER_PAGE;
                    let page = page.min(max_page);
                    view = View::Catalogs { page };
                    paint_catalogs(&mut w, &catalogs, page, "", s);
                }
                Action::ShowAddCatalog => {
                    view = View::AddCatalog;
                    paint_add_catalog(&mut w, "", "https://", "", s);
                }
                Action::SubmitAddCatalog(raw_name, raw_url) => {
                    let url = raw_url.trim().to_string();
                    let name_clean = raw_name.trim().to_string();
                    if !is_valid_http_url(&url) {
                        let err = "Please enter a valid http:// or https:// URL.";
                        view = View::AddCatalog;
                        paint_add_catalog(&mut w, &name_clean, &url, err, s);
                        continue;
                    }
                    let name = if name_clean.is_empty() {
                        default_catalog_name(&url)
                    } else {
                        name_clean
                    };
                    catalogs.push(CatalogItem {
                        name: name.clone(),
                        url: url.clone(),
                        builtin: false,
                    });
                    if let Err(e) = save_custom_catalogs(&catalogs) {
                        eprintln!("save opds catalogs: {e}");
                    }
                    nav_stack.clear();
                    let request_id = next_request_id;
                    next_request_id += 1;
                    view = View::Loading { request_id };
                    paint_loading(&mut w, &name, &url, s);
                    spawn_fetch(url, request_id, s);
                }
                Action::RemoveCatalog(index) => {
                    let status = if let Some(item) = catalogs.get(index)
                        && !item.builtin
                    {
                        catalogs.remove(index);
                        match save_custom_catalogs(&catalogs) {
                            Ok(()) => "Catalog removed.".into(),
                            Err(e) => format!("Save failed: {e}"),
                        }
                    } else {
                        String::new()
                    };
                    let max_page = catalogs.len().saturating_sub(1) / ITEMS_PER_PAGE;
                    let page = match view {
                        View::Catalogs { page } => page.min(max_page),
                        _ => 0,
                    };
                    view = View::Catalogs { page };
                    paint_catalogs(&mut w, &catalogs, page, &status, s);
                }
                Action::ToggleKeys => {
                    if let Err(e) = send(&Command::ToggleKeys) {
                        eprintln!("keyboard toggle: {e}");
                    }
                }
                Action::OpenFeed {
                    title,
                    url,
                    push_current,
                } => {
                    if push_current && let View::Feed { feed, page } = &view {
                        nav_stack.push(NavFrame {
                            feed: feed.clone(),
                            page: *page,
                        });
                    }
                    let request_id = next_request_id;
                    next_request_id += 1;
                    view = View::Loading { request_id };
                    paint_loading(&mut w, &title, &url, s);
                    spawn_fetch(url, request_id, s);
                }
                Action::FeedLoaded { request_id, result } => {
                    let matches_active = matches!(
                        view,
                        View::Loading { request_id: active } if active == request_id
                    );
                    if !matches_active {
                        continue;
                    }
                    match result {
                        Ok(feed) => {
                            paint_feed(&mut w, &feed, 0, "", s);
                            view = View::Feed { feed, page: 0 };
                        }
                        Err(err) => {
                            if let Some(prev) = nav_stack.pop() {
                                paint_feed(&mut w, &prev.feed, prev.page, &err, s);
                                view = View::Feed {
                                    feed: prev.feed,
                                    page: prev.page,
                                };
                            } else {
                                paint_catalogs(&mut w, &catalogs, 0, &err, s);
                                view = View::Catalogs { page: 0 };
                            }
                        }
                    }
                }
                Action::FeedPage(new_page) => {
                    if let View::Feed { feed, page } = &mut view {
                        let max_page = feed.entries.len().saturating_sub(1) / ITEMS_PER_PAGE;
                        *page = new_page.min(max_page);
                        paint_feed(&mut w, feed, *page, "", s);
                    }
                }
                Action::Back => match view {
                    View::BookDetail { feed, page, .. } => {
                        paint_feed(&mut w, &feed, page, "", s);
                        view = View::Feed { feed, page };
                    }
                    View::Feed { .. } | View::Loading { .. } => {
                        if let Some(prev) = nav_stack.pop() {
                            paint_feed(&mut w, &prev.feed, prev.page, "", s);
                            view = View::Feed {
                                feed: prev.feed,
                                page: prev.page,
                            };
                        } else {
                            paint_catalogs(&mut w, &catalogs, 0, "", s);
                            view = View::Catalogs { page: 0 };
                        }
                    }
                    View::AddCatalog | View::Catalogs { .. } => {
                        paint_catalogs(&mut w, &catalogs, 0, "", s);
                        view = View::Catalogs { page: 0 };
                    }
                },
                Action::OpenBook(entry_index) => {
                    if let View::Feed { feed, page } = &view
                        && entry_index < feed.entries.len()
                    {
                        let feed = feed.clone();
                        let page = *page;
                        paint_book_detail(
                            &mut w,
                            &feed.entries[entry_index],
                            &DownloadState::Idle,
                            s,
                        );
                        view = View::BookDetail {
                            feed,
                            page,
                            entry_index,
                            download: DownloadState::Idle,
                            download_id: 0,
                        };
                    }
                }
                Action::DownloadBook => {
                    if let View::BookDetail {
                        feed,
                        entry_index,
                        download,
                        download_id,
                        ..
                    } = &mut view
                        && !matches!(download, DownloadState::Downloading)
                        && let Some(entry) = feed.entries.get(*entry_index)
                        && let Some(epub_url) = entry.epub_url.clone()
                    {
                        let req_id = next_request_id;
                        next_request_id += 1;
                        *download = DownloadState::Downloading;
                        *download_id = req_id;
                        let title = entry.title.clone();
                        paint_book_detail(&mut w, entry, download, s);
                        spawn_download(epub_url, title, req_id, s);
                    }
                }
                Action::DownloadFinished { request_id, result } => {
                    if let View::BookDetail {
                        feed,
                        entry_index,
                        download,
                        download_id,
                        ..
                    } = &mut view
                        && *download_id == request_id
                        && let Some(entry) = feed.entries.get(*entry_index)
                    {
                        *download = match result {
                            Ok(path) => DownloadState::Downloaded(path),
                            Err(err) => DownloadState::Failed(err),
                        };
                        paint_book_detail(&mut w, entry, download, s);
                    }
                }
                Action::OpenInReader(path) => {
                    if let Err(e) = process::Command::new("folio-reader").arg(&path).spawn()
                        && let View::BookDetail {
                            feed,
                            entry_index,
                            download,
                            ..
                        } = &mut view
                        && let Some(entry) = feed.entries.get(*entry_index)
                    {
                        *download = DownloadState::Failed(format!("Could not launch Reader: {e}"));
                        paint_book_detail(&mut w, entry, download, s);
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_atom_feed_with_subsections_epubs_and_next_link() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:dc="http://purl.org/dc/terms/">
  <title>Standard Ebooks &amp; Classics</title>
  <link rel="self" href="/feeds/opds/all" type="application/atom+xml"/>
  <link rel="next" href="?page=2&amp;sort=new" type="application/atom+xml"/>
  <entry>
    <title>Newest Releases</title>
    <summary>Recently added public domain editions.</summary>
    <link rel="subsection" href="/feeds/opds/new-releases" type="application/atom+xml;profile=opds-catalog;kind=acquisition"/>
  </entry>
  <entry>
    <title>Pride &amp; Prejudice</title>
    <author><name>Jane Austen</name></author>
    <summary type="html">&lt;p&gt;A classic &lt;em&gt;novel&lt;/em&gt; of manners.&lt;/p&gt;</summary>
    <link rel="http://opds-spec.org/acquisition" href="/ebooks/pride/pride.kepub.epub" type="application/epub+zip"/>
    <link rel="http://opds-spec.org/acquisition" href="/ebooks/pride/pride.epub" type="application/epub+zip"/>
  </entry>
  <entry>
    <title><![CDATA[Moby-Dick; or, The Whale]]></title>
    <dc:creator>Herman Melville</dc:creator>
    <content type="xhtml"><div><p>Call me Ishmael.</p><p>A whaling voyage.</p></div></content>
    <link rel="http://opds-spec.org/acquisition/open-access" href="downloads/moby-dick.epub" type="application/epub+zip"/>
  </entry>
</feed>"#;

        let feed = parse_opds_feed(xml, "https://standardebooks.org/feeds/opds/all");
        assert_eq!(feed.title, "Standard Ebooks & Classics");
        assert_eq!(
            feed.next_url.as_deref(),
            Some("https://standardebooks.org/feeds/opds/all?page=2&sort=new")
        );
        assert_eq!(feed.entries.len(), 3);

        assert!(!feed.entries[0].is_book());
        assert_eq!(feed.entries[0].title, "Newest Releases");
        assert_eq!(
            feed.entries[0].subsection_url.as_deref(),
            Some("https://standardebooks.org/feeds/opds/new-releases")
        );

        assert!(feed.entries[1].is_book());
        assert_eq!(feed.entries[1].title, "Pride & Prejudice");
        assert_eq!(feed.entries[1].author, "Jane Austen");
        assert_eq!(feed.entries[1].summary, "A classic novel of manners.");
        assert_eq!(
            feed.entries[1].epub_url.as_deref(),
            Some("https://standardebooks.org/ebooks/pride/pride.epub")
        );

        assert!(feed.entries[2].is_book());
        assert_eq!(feed.entries[2].title, "Moby-Dick; or, The Whale");
        assert_eq!(feed.entries[2].author, "Herman Melville");
        assert_eq!(
            feed.entries[2].summary,
            "Call me Ishmael. A whaling voyage."
        );
        assert_eq!(
            feed.entries[2].epub_url.as_deref(),
            Some("https://standardebooks.org/feeds/opds/downloads/moby-dick.epub")
        );
    }

    #[test]
    fn resolves_relative_and_absolute_urls() {
        assert_eq!(
            resolve_url(
                "https://standardebooks.org/feeds/opds",
                "https://example.org/book.epub"
            ),
            "https://example.org/book.epub"
        );
        assert_eq!(
            resolve_url("https://standardebooks.org/feeds/opds", "/ebooks/1.epub"),
            "https://standardebooks.org/ebooks/1.epub"
        );
        assert_eq!(
            resolve_url("https://m.gutenberg.org/ebooks.opds/", "search.opds?q=a"),
            "https://m.gutenberg.org/ebooks.opds/search.opds?q=a"
        );
        assert_eq!(
            resolve_url(
                "https://example.org/opds/sub/catalog.xml",
                "../books/./tale.epub"
            ),
            "https://example.org/opds/books/tale.epub"
        );
        assert_eq!(
            resolve_url("https://example.org/opds/feed?page=1", "?page=2"),
            "https://example.org/opds/feed?page=2"
        );
        assert_eq!(
            resolve_url("https://example.org/opds/", "//cdn.example.org/file.epub"),
            "https://cdn.example.org/file.epub"
        );
    }

    #[test]
    fn unescapes_named_and_numeric_xml_entities() {
        assert_eq!(
            unescape_xml("A &amp; B &lt;C&gt; &quot;D&quot; &apos;E&apos;"),
            "A & B <C> \"D\" 'E'"
        );
        assert_eq!(
            unescape_xml("dash&#8212;quote&#x2019;"),
            "dash\u{2014}quote\u{2019}"
        );
        assert_eq!(
            unescape_xml("keep &unknown; and &bare"),
            "keep &unknown; and &bare"
        );
    }

    #[test]
    fn sanitizes_epub_filenames_safely() {
        assert_eq!(
            sanitize_epub_filename("Pride & Prejudice"),
            "Pride_Prejudice.epub"
        );
        assert_eq!(
            sanitize_epub_filename("../../etc/passwd"),
            "etc_passwd.epub"
        );
        assert_eq!(
            sanitize_epub_filename("Already_Named.EPUB"),
            "Already_Named.epub"
        );
        assert_eq!(sanitize_epub_filename("   ///...   "), "book.epub");
        assert_eq!(
            sanitize_epub_filename("Moby-Dick: Or, The Whale"),
            "Moby-Dick_Or_The_Whale.epub"
        );
        assert_eq!(sanitize_epub_filename("Café"), "Café.epub");
    }

    #[test]
    fn parses_and_serializes_custom_catalogs() {
        let raw = "# comment\n\nMy Calibre | http://192.168.1.5:8080/opds\nBad|ftp://example.org\n";
        let parsed = parse_custom_catalogs(raw);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "My Calibre");
        assert_eq!(parsed[0].url, "http://192.168.1.5:8080/opds");
        assert!(!parsed[0].builtin);

        let serialized = serialize_custom_catalogs(&parsed);
        assert_eq!(serialized, "My Calibre|http://192.168.1.5:8080/opds\n");
    }
}
