//! Portrait-space damage measured after quantization. The kernel owns
//! rotation, DMA alignment and the cleanup history of each physical tile.
use super::{H, Refresh, STRIDE, W};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Waveform {
    Init = 0,
    Du = 1,
    Gc16 = 2,
    A2 = 4,
    Gl16 = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Partial,
    Full,
    Initialize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rect {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}
impl Rect {
    const SCREEN: Self = Self {
        left: 0,
        top: 0,
        width: W,
        height: H,
    };
    fn area(self) -> usize {
        self.width * self.height
    }
    fn union(self, r: Self) -> Self {
        let left = self.left.min(r.left);
        let top = self.top.min(r.top);
        Self {
            left,
            top,
            width: (self.left + self.width).max(r.left + r.width) - left,
            height: (self.top + self.height).max(r.top + r.height) - top,
        }
    }
}

/// Returns true when every changed destination pixel inside `rect` is pure
/// white (`0`) or pure black (`255`), making it safe for fast, flash-free DU.
pub(super) fn is_monochrome(old: &[u8], new: &[u8], rect: Rect) -> bool {
    if old.len() != new.len() {
        return false;
    }
    for y in rect.top..rect.top + rect.height {
        let row = y * STRIDE;
        let old_row = &old[row + rect.left..row + rect.left + rect.width];
        let new_row = &new[row + rect.left..row + rect.left + rect.width];
        for (&before, &after) in old_row.iter().zip(new_row) {
            if before != after && after != 0 && after != 255 {
                return false;
            }
        }
    }
    true
}

pub(super) fn plan(
    old: &[u8],
    new: &[u8],
    request: Refresh,
    can_split: bool,
) -> Vec<(Rect, Mode, Waveform)> {
    if request == Refresh::Clean {
        return vec![(Rect::SCREEN, Mode::Initialize, Waveform::Gc16)];
    }
    if old.len() != new.len() {
        return vec![(Rect::SCREEN, Mode::Full, Waveform::Gc16)];
    }
    let mut runs: Vec<Rect> = Vec::new();
    for (top, (before, after)) in old
        .as_chunks::<STRIDE>()
        .0
        .iter()
        .zip(new.as_chunks::<STRIDE>().0)
        .enumerate()
    {
        if before == after {
            continue;
        }
        let mut pixels = before[..W].iter().zip(&after[..W]);
        let Some(left) = pixels.position(|(a, b)| a != b) else {
            continue;
        };
        let width = pixels.rposition(|(a, b)| a != b).map_or(1, |i| i + 2);
        let row = Rect {
            top,
            left,
            width,
            height: 1,
        };
        if let Some(last) = runs.last_mut()
            && top < last.top + last.height + 32
        {
            *last = last.union(row);
        } else {
            runs.push(row);
        }
    }
    let Some(bounds) = runs.iter().copied().reduce(Rect::union) else {
        return vec![];
    };
    let mode = if request == Refresh::Hint {
        Mode::Full
    } else {
        Mode::Partial
    };
    // Only split into two regions when both halves qualify for fast DU (~220 ms).
    // Never split slow GC16/GL16 scans into 2x600 ms back-to-back refreshes.
    if can_split && mode == Mode::Partial && runs.len() > 1 && bounds.area() > W * H / 8 {
        let mut best = None;
        let mut cost = bounds.area() / 2;
        for i in 1..runs.len() {
            let a = runs[..i].iter().copied().reduce(Rect::union).unwrap();
            let b = runs[i..].iter().copied().reduce(Rect::union).unwrap();
            if a.area() + b.area() < cost {
                cost = a.area() + b.area();
                best = Some((a, b));
            }
        }
        if let Some((a, b)) = best
            && is_monochrome(old, new, a)
            && is_monochrome(old, new, b)
        {
            return vec![
                (a, Mode::Partial, Waveform::Du),
                (b, Mode::Partial, Waveform::Du),
            ];
        }
    }
    if bounds.area() > W * H / 2 {
        vec![(
            Rect::SCREEN,
            if request == Refresh::Hint {
                Mode::Initialize
            } else {
                Mode::Full
            },
            Waveform::Gc16,
        )]
    } else {
        let waveform = if mode == Mode::Full {
            Waveform::Gc16
        } else if is_monochrome(old, new, bounds) {
            Waveform::Du
        } else {
            Waveform::Gl16
        };
        vec![(bounds, mode, waveform)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edges_and_padding() {
        let old = vec![0; STRIDE * H];
        let mut next = old.clone();
        next[W] = 255;
        assert!(plan(&old, &next, Refresh::Edit, true).is_empty());
        next[(H - 1) * STRIDE + W - 1] = 17;
        let corner = Rect {
            left: W - 1,
            top: H - 1,
            width: 1,
            height: 1,
        };
        assert_eq!(
            plan(&old, &next, Refresh::Edit, true),
            [(corner, Mode::Partial, Waveform::Gl16)]
        );
        assert_eq!(
            plan(&old, &next, Refresh::Hint, true),
            [(corner, Mode::Full, Waveform::Gc16)]
        );
        assert_eq!(
            plan(&old, &old, Refresh::Clean, true),
            [(Rect::SCREEN, Mode::Initialize, Waveform::Gc16)]
        );
        next[(H - 1) * STRIDE + W - 1] = 255;
        assert_eq!(
            plan(&old, &next, Refresh::Edit, true),
            [(corner, Mode::Partial, Waveform::Du)]
        );
    }
    #[test]
    fn split_only_for_fast_du_not_grayscale() {
        let old = vec![0; STRIDE * H];

        // Pure B&W changes in top bar and bottom keyboard split into two fast DU scans.
        let mut bw = old.clone();
        bw[0..120].fill(255);
        bw[850 * STRIDE + 620..850 * STRIDE + 641].fill(255);
        let updates = plan(&old, &bw, Refresh::Edit, true);
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].0.width, 120);
        assert_eq!(updates[0].2, Waveform::Du);
        assert_eq!(updates[1].0.width, 21);
        assert_eq!(updates[1].2, Waveform::Du);

        // Grayscale pixels do NOT split into two slow GC16/GL16 scans.
        let mut gray = old.clone();
        gray[0..120].fill(17);
        gray[850 * STRIDE + 620..850 * STRIDE + 641].fill(255);
        let single = plan(&old, &gray, Refresh::Edit, true);
        assert_eq!(single, [(Rect::SCREEN, Mode::Full, Waveform::Gc16)]);

        assert_eq!(
            plan(&old, &bw, Refresh::Standard, false),
            [(Rect::SCREEN, Mode::Full, Waveform::Gc16)]
        );
        bw.fill(255);
        assert_eq!(
            plan(&old, &bw, Refresh::Edit, true),
            [(Rect::SCREEN, Mode::Full, Waveform::Gc16)]
        );
        assert_eq!(
            plan(&[], &bw, Refresh::Edit, true),
            [(Rect::SCREEN, Mode::Full, Waveform::Gc16)]
        );
    }
}
