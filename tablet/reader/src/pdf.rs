//! PDF document support via MuPDF (`mutool`) plus KOReader-style auto-margin cropping.

use anyhow::{Context, Result, anyhow, ensure};
use std::{path::Path, process::Command};

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const MAX_RENDER_BYTES: usize = 24 * 1024 * 1024;
pub const AUTO_CROP_THRESHOLD: u8 = 245;
pub const AUTO_CROP_PAD_PX: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// Parse the `Pages: N` line from `mutool info -M <path>` stdout.
pub fn parse_mutool_pages(stdout: &str) -> Option<usize> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Pages:")
            .or_else(|| trimmed.strip_prefix("pages:"))
        {
            let count = rest.split_whitespace().next()?.parse::<usize>().ok()?;
            if count > 0 {
                return Some(count);
            }
        }
    }
    None
}

/// Query total page count for a PDF file using `mutool info -M <path>`.
pub fn page_count(path: &Path) -> Result<usize> {
    let output = Command::new("mutool")
        .args(["info", "-M"])
        .arg(path)
        .output()
        .context("MuPDF (mutool) is not installed or could not be started")?;
    ensure!(
        output.status.success(),
        "mutool info failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_mutool_pages(&stdout)
        .ok_or_else(|| anyhow!("Could not determine PDF page count from mutool output"))
}

/// Render a 0-based PDF page to grayscale 150 DPI PNG bytes via `mutool draw`.
pub fn render_page_png(path: &Path, page_zero_based: usize) -> Result<Vec<u8>> {
    let page_arg = (page_zero_based + 1).to_string();
    let output = Command::new("mutool")
        .args(["draw", "-F", "png", "-G", "-r", "150", "-o", "-"])
        .arg(path)
        .arg(&page_arg)
        .output()
        .context("MuPDF (mutool) is not installed or could not be started")?;
    ensure!(
        output.status.success(),
        "mutool draw failed on page {}: {}",
        page_arg,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    ensure!(
        output.stdout.len() >= PNG_MAGIC.len() && output.stdout.starts_with(PNG_MAGIC),
        "mutool did not emit valid PNG data for page {page_arg}"
    );
    ensure!(
        output.stdout.len() <= MAX_RENDER_BYTES,
        "Rendered PDF page exceeds 24 MiB limit"
    );
    Ok(output.stdout)
}

/// Find the tight bounding box of all non-white pixels (`value < threshold`)
/// and expand it by `pad` pixels clamped to image bounds.
///
/// Supports 1 (L8), 2 (LA8), 3 (RGB8), and 4 (RGBA8) channel pixel buffers.
/// Returns `None` if the image is blank/empty or buffer dimensions do not match.
pub fn compute_content_bbox(
    pixels: &[u8],
    width: usize,
    height: usize,
    channels: usize,
    threshold: u8,
    pad: usize,
) -> Option<CropRect> {
    if width == 0 || height == 0 || !(1..=4).contains(&channels) {
        return None;
    }
    let expected = width.checked_mul(height)?.checked_mul(channels)?;
    if pixels.len() < expected {
        return None;
    }

    let color_channels = match channels {
        1 | 2 => 1,
        _ => 3,
    };

    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;

    for y in 0..height {
        let row_off = y * width * channels;
        for x in 0..width {
            let p = row_off + x * channels;
            let mut dark = false;
            for c in 0..color_channels {
                if pixels[p + c] < threshold {
                    dark = true;
                    break;
                }
            }
            if dark {
                found = true;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }

    if !found {
        return None;
    }

    let x0 = min_x.saturating_sub(pad);
    let y0 = min_y.saturating_sub(pad);
    let x1 = (max_x + 1 + pad).min(width);
    let y1 = (max_y + 1 + pad).min(height);
    Some(CropRect {
        x: x0,
        y: y0,
        w: x1.saturating_sub(x0).max(1),
        h: y1.saturating_sub(y0).max(1),
    })
}

/// Extract a rectangular sub-buffer from an interleaved pixel buffer.
pub fn crop_pixel_buffer(
    pixels: &[u8],
    width: usize,
    height: usize,
    channels: usize,
    rect: CropRect,
) -> Vec<u8> {
    if rect.w == 0 || rect.h == 0 || rect.x + rect.w > width || rect.y + rect.h > height {
        return Vec::new();
    }
    let row_bytes = rect.w * channels;
    let mut out = Vec::with_capacity(row_bytes * rect.h);
    for y in rect.y..rect.y + rect.h {
        let start = (y * width + rect.x) * channels;
        out.extend_from_slice(&pixels[start..start + row_bytes]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mutool_info_page_count() {
        let sample = "\
book.pdf:
PDF-1.7
Info object (1 0 R):
Pages: 342
Mediaboxes (1):
\t1\t(2 0 R):\t[ 0 0 612 792 ]
";
        assert_eq!(parse_mutool_pages(sample), Some(342));
        assert_eq!(parse_mutool_pages("Pages: 0\n"), None);
        assert_eq!(parse_mutool_pages("No page count here"), None);
    }

    #[test]
    fn computes_auto_crop_bbox_and_crops_grayscale_buffer() {
        let (w, h) = (100usize, 80usize);
        let mut img = vec![255u8; w * h];
        // Draw dark text block in x=25..70, y=15..60
        for y in 15..60 {
            for x in 25..70 {
                img[y * w + x] = 40;
            }
        }
        let rect = compute_content_bbox(&img, w, h, 1, AUTO_CROP_THRESHOLD, 5).unwrap();
        assert_eq!(
            rect,
            CropRect {
                x: 20,
                y: 10,
                w: 55,
                h: 55
            }
        );

        let cropped = crop_pixel_buffer(&img, w, h, 1, rect);
        assert_eq!(cropped.len(), 55 * 55);
        // Padding corner is white, interior is dark
        assert_eq!(cropped[0], 255);
        assert_eq!(cropped[5 * 55 + 5], 40);
    }

    #[test]
    fn computes_auto_crop_bbox_on_rgb_and_handles_blank_page() {
        let (w, h) = (20usize, 20usize);
        let blank = vec![250u8; w * h * 3];
        assert_eq!(compute_content_bbox(&blank, w, h, 3, 245, 2), None);

        let mut rgb = blank;
        let idx = (10 * w + 8) * 3;
        rgb[idx] = 200; // dark red channel < 245
        let rect = compute_content_bbox(&rgb, w, h, 3, 245, 2).unwrap();
        assert_eq!(
            rect,
            CropRect {
                x: 6,
                y: 8,
                w: 5,
                h: 5
            }
        );
    }
}
