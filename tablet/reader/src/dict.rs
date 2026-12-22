//! Pure-Rust offline StarDict dictionary reader (`.ifo` + `.idx` + `.dict` / `.dict.dz`).

use anyhow::{Context, Result, anyhow, ensure};
use flate2::read::GzDecoder;
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use crate::epub_layout::decode_entities;

const MAX_IDX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DEF_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StarDictInfo {
    pub bookname: String,
    pub wordcount: usize,
    pub idx_offset_bits: u8,
    pub same_type_sequence: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StarDict {
    pub info: StarDictInfo,
    pub idx_path: PathBuf,
    pub idx_gzipped: bool,
    pub dict_path: PathBuf,
    pub dict_gzipped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdxEntry {
    pub word: String,
    pub offset: u64,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictResult {
    pub dict_name: String,
    pub word: String,
    pub definition: String,
}

/// Parse a StarDict `.ifo` metadata file.
pub fn parse_ifo(raw: &str) -> Result<StarDictInfo> {
    let mut bookname = String::new();
    let mut wordcount = 0usize;
    let mut idx_offset_bits = 32u8;
    let mut same_type_sequence = String::new();
    let mut has_header = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("StarDict's dict ifo file") {
            has_header = true;
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            match key.trim() {
                "bookname" => bookname = val.trim().to_owned(),
                "wordcount" => {
                    wordcount = val.trim().parse::<usize>().unwrap_or(0);
                }
                "idxoffsetbits" => {
                    if val.trim() == "64" {
                        idx_offset_bits = 64;
                    }
                }
                "sametypesequence" => same_type_sequence = val.trim().to_owned(),
                _ => {}
            }
        }
    }

    ensure!(
        has_header || !bookname.is_empty(),
        "Not a valid StarDict .ifo file"
    );
    if bookname.is_empty() {
        bookname = "Dictionary".to_owned();
    }
    Ok(StarDictInfo {
        bookname,
        wordcount,
        idx_offset_bits,
        same_type_sequence,
    })
}

/// Parse binary `.idx` bytes and return case-insensitive exact + prefix matches.
pub fn search_idx_bytes(data: &[u8], offset_bits: u8, query: &str, limit: usize) -> Vec<IdxEntry> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || limit == 0 {
        return Vec::new();
    }

    let offset_len = if offset_bits == 64 { 8usize } else { 4usize };
    let mut exact = Vec::new();
    let mut prefix = Vec::new();
    let mut pos = 0usize;

    while pos < data.len() {
        let Some(nul_rel) = data[pos..].iter().position(|&b| b == 0) else {
            break;
        };
        let word_bytes = &data[pos..pos + nul_rel];
        pos += nul_rel + 1;
        if pos + offset_len + 4 > data.len() {
            break;
        }
        let offset = if offset_len == 8 {
            u64::from_be_bytes(data[pos..pos + 8].try_into().unwrap())
        } else {
            u64::from(u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()))
        };
        pos += offset_len;
        let size = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap());
        pos += 4;

        let Ok(word) = std::str::from_utf8(word_bytes) else {
            continue;
        };
        let lower = word.to_lowercase();
        if lower == needle {
            exact.push(IdxEntry {
                word: word.to_owned(),
                offset,
                size,
            });
        } else if prefix.len() < limit && lower.starts_with(&needle) {
            prefix.push(IdxEntry {
                word: word.to_owned(),
                offset,
                size,
            });
        }
    }

    exact.extend(prefix);
    exact.truncate(limit);
    exact
}

/// Discover all StarDict dictionaries in the given directories (scanning 1 subdirectory deep).
pub fn discover_dictionaries(dirs: &[PathBuf]) -> Vec<StarDict> {
    let mut found = Vec::new();
    for dir in dirs {
        scan_dict_dir(dir, 0, &mut found);
    }
    found.sort_by(|a, b| a.info.bookname.cmp(&b.info.bookname));
    found
}

/// Discover installed StarDict dictionaries from `folio_core::dicts_dirs()`.
pub fn discover_installed() -> Vec<StarDict> {
    discover_dictionaries(&folio_core::dicts_dirs())
}

fn scan_dict_dir(dir: &Path, depth: usize, out: &mut Vec<StarDict>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() && depth < 1 {
            scan_dict_dir(&path, depth + 1, out);
        } else if meta.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ifo"))
            && let Some(dict) = load_stardict_from_ifo(&path)
        {
            out.push(dict);
        }
    }
}

fn load_stardict_from_ifo(ifo_path: &Path) -> Option<StarDict> {
    let raw = fs::read_to_string(ifo_path).ok()?;
    let info = parse_ifo(&raw).ok()?;

    let idx_plain = ifo_path.with_extension("idx");
    let idx_gz = PathBuf::from(format!("{}.gz", idx_plain.display()));
    let (idx_path, idx_gzipped) = if idx_plain.is_file() {
        (idx_plain, false)
    } else if idx_gz.is_file() {
        (idx_gz, true)
    } else {
        return None;
    };

    let dict_plain = ifo_path.with_extension("dict");
    let dict_dz = PathBuf::from(format!("{}.dz", dict_plain.display()));
    let (dict_path, dict_gzipped) = if dict_plain.is_file() {
        (dict_plain, false)
    } else if dict_dz.is_file() {
        (dict_dz, true)
    } else {
        return None;
    };

    Some(StarDict {
        info,
        idx_path,
        idx_gzipped,
        dict_path,
        dict_gzipped,
    })
}

impl StarDict {
    fn read_idx_bytes(&self) -> Result<Vec<u8>> {
        let file = fs::File::open(&self.idx_path)
            .with_context(|| format!("Cannot open {}", self.idx_path.display()))?;
        let mut buf = Vec::new();
        if self.idx_gzipped {
            GzDecoder::new(file)
                .take(MAX_IDX_BYTES + 1)
                .read_to_end(&mut buf)?;
        } else {
            file.take(MAX_IDX_BYTES + 1).read_to_end(&mut buf)?;
        }
        ensure!(
            buf.len() as u64 <= MAX_IDX_BYTES,
            "Dictionary index exceeds 32 MiB limit"
        );
        Ok(buf)
    }

    fn read_definition_bytes(&self, offset: u64, size: u32) -> Result<Vec<u8>> {
        let to_read = (size as usize).min(MAX_DEF_BYTES);
        let mut file = fs::File::open(&self.dict_path)
            .with_context(|| format!("Cannot open {}", self.dict_path.display()))?;
        let mut buf = Vec::with_capacity(to_read);
        if self.dict_gzipped {
            let mut gz = GzDecoder::new(file);
            io::copy(&mut gz.by_ref().take(offset), &mut io::sink())?;
            gz.take(to_read as u64).read_to_end(&mut buf)?;
        } else {
            file.seek(SeekFrom::Start(offset))?;
            file.take(to_read as u64).read_to_end(&mut buf)?;
        }
        Ok(buf)
    }

    /// Look up `query` (exact + prefix matches) in this dictionary.
    pub fn lookup(&self, query: &str, limit: usize) -> Result<Vec<DictResult>> {
        let idx = self.read_idx_bytes()?;
        let entries = search_idx_bytes(&idx, self.info.idx_offset_bits, query, limit);
        let mut results = Vec::with_capacity(entries.len());
        for entry in entries {
            let raw = self.read_definition_bytes(entry.offset, entry.size)?;
            let definition = format_definition(&raw, &self.info.same_type_sequence);
            if !definition.is_empty() {
                results.push(DictResult {
                    dict_name: self.info.bookname.clone(),
                    word: entry.word,
                    definition,
                });
            }
        }
        Ok(results)
    }
}

/// Look up a word across multiple installed dictionaries.
pub fn lookup_all(dicts: &[StarDict], query: &str, max_total: usize) -> Result<Vec<DictResult>> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut exact = Vec::new();
    let mut others = Vec::new();
    let needle = trimmed.to_lowercase();
    let mut last_err = None;

    for dict in dicts {
        match dict.lookup(trimmed, max_total) {
            Ok(items) => {
                for item in items {
                    if item.word.to_lowercase() == needle {
                        exact.push(item);
                    } else {
                        others.push(item);
                    }
                }
            }
            Err(e) => last_err = Some(e),
        }
    }

    exact.extend(others);
    exact.truncate(max_total);
    if exact.is_empty()
        && let Some(err) = last_err
    {
        return Err(anyhow!(err));
    }
    Ok(exact)
}

/// Format raw StarDict payload bytes into clean readable text for e-ink display.
pub fn format_definition(raw: &[u8], same_type_sequence: &str) -> String {
    let text = if same_type_sequence.is_empty() {
        extract_typed_fields(raw)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    let needs_markup_strip = same_type_sequence.contains(['h', 'x', 'g'])
        || text.contains("<br")
        || text.contains("</p>")
        || text.contains("<b>")
        || text.contains("<i>")
        || text.contains("<div");
    let cleaned = if needs_markup_strip {
        strip_definition_markup(&text)
    } else {
        text
    };
    let mut out_lines = Vec::new();
    let mut prev_blank = true;
    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !prev_blank {
                out_lines.push(String::new());
                prev_blank = true;
            }
        } else {
            out_lines.push(trimmed.to_owned());
            prev_blank = false;
        }
    }
    while out_lines.last().is_some_and(String::is_empty) {
        out_lines.pop();
    }
    out_lines.join("\n")
}

fn extract_typed_fields(raw: &[u8]) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let kind = raw[pos];
        pos += 1;
        if kind.is_ascii_lowercase() {
            let end = raw[pos..]
                .iter()
                .position(|&b| b == 0)
                .map(|r| pos + r)
                .unwrap_or(raw.len());
            if matches!(kind, b'm' | b'h' | b'x' | b'g' | b't' | b'y' | b'k') {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&String::from_utf8_lossy(&raw[pos..end]));
            }
            pos = (end + 1).min(raw.len());
        } else {
            if pos + 4 > raw.len() {
                break;
            }
            let len = u32::from_be_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
            pos = (pos + 4).saturating_add(len).min(raw.len());
        }
    }
    out
}

fn strip_definition_markup(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel) = input[i + 1..].find('>')
        {
            let tag = input[i + 1..i + 1 + rel]
                .trim()
                .trim_start_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches('/')
                .to_ascii_lowercase();
            if matches!(tag.as_str(), "br" | "p" | "div" | "li" | "tr" | "dt" | "dd") {
                out.push('\n');
            }
            i += rel + 2;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    decode_entities(&out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::{
        io::Write,
        sync::atomic::{AtomicUsize, Ordering},
    };

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "folio-dict-test-{}-{}-{}",
            name,
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_idx(entries: &[(&str, u32, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(word, off, len) in entries {
            out.extend_from_slice(word.as_bytes());
            out.push(0);
            out.extend_from_slice(&off.to_be_bytes());
            out.extend_from_slice(&len.to_be_bytes());
        }
        out
    }

    #[test]
    fn parses_stardict_ifo_and_idx() {
        let ifo = "\
StarDict's dict ifo file
version=2.4.2
wordcount=2
idxfilesize=30
bookname=Concise English
sametypesequence=m
";
        let info = parse_ifo(ifo).unwrap();
        assert_eq!(info.bookname, "Concise English");
        assert_eq!(info.wordcount, 2);
        assert_eq!(info.idx_offset_bits, 32);
        assert_eq!(info.same_type_sequence, "m");

        let idx = build_idx(&[
            ("apple", 0, 12),
            ("application", 12, 20),
            ("banana", 32, 10),
        ]);
        let hits = search_idx_bytes(&idx, 32, "App", 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].word, "apple");
        assert_eq!(hits[1].word, "application");

        let exact = search_idx_bytes(&idx, 32, "APPLE", 5);
        assert_eq!(exact[0].word, "apple");
        assert_eq!(exact[0].offset, 0);
        assert_eq!(exact[0].size, 12);
    }

    #[test]
    fn discovers_and_reads_gzipped_dict_dz() {
        let dir = temp_dir("dz");
        let sub = dir.join("mini");
        fs::create_dir_all(&sub).unwrap();

        let def1 = b"<b>e-ink</b>: electronic paper display.<br/>Crisp &amp; low power.";
        let def2 = b"folio: a leaf of paper or an e-reader OS.";
        let mut dict_plain = Vec::new();
        dict_plain.extend_from_slice(def1);
        let off2 = dict_plain.len() as u32;
        dict_plain.extend_from_slice(def2);

        let idx = build_idx(&[
            ("e-ink", 0, def1.len() as u32),
            ("folio", off2, def2.len() as u32),
        ]);
        let ifo = format!(
            "StarDict's dict ifo file\nversion=2.4.2\nwordcount=2\nidxfilesize={}\nbookname=Mini Test\nsametypesequence=h\n",
            idx.len()
        );

        fs::write(sub.join("mini.ifo"), ifo).unwrap();
        fs::write(sub.join("mini.idx"), idx).unwrap();

        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&dict_plain).unwrap();
        let gz_bytes = enc.finish().unwrap();
        fs::write(sub.join("mini.dict.dz"), gz_bytes).unwrap();

        let dicts = discover_dictionaries(std::slice::from_ref(&dir));
        assert_eq!(dicts.len(), 1);
        assert_eq!(dicts[0].info.bookname, "Mini Test");
        assert!(dicts[0].dict_gzipped);

        let res = lookup_all(&dicts, "E-INK", 5).unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].word, "e-ink");
        assert_eq!(
            res[0].definition,
            "e-ink: electronic paper display.\nCrisp & low power."
        );

        let res2 = lookup_all(&dicts, "fol", 5).unwrap();
        assert_eq!(res2.len(), 1);
        assert_eq!(res2[0].word, "folio");
        assert!(res2[0].definition.contains("e-reader OS"));

        let _ = fs::remove_dir_all(&dir);
    }
}
