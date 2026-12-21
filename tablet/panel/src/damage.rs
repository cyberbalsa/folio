//! Portrait-space damage measured after quantization. The kernel owns
//! rotation, DMA alignment and the cleanup history of each physical tile.
use super::{H, Refresh, STRIDE, W};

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

pub(super) fn plan(old: &[u8], new: &[u8], request: Refresh, can_split: bool) -> Vec<(Rect, Mode)> {
    if request == Refresh::Clean {
        return vec![(Rect::SCREEN, Mode::Initialize)];
    }
    if old.len() != new.len() {
        return vec![(Rect::SCREEN, Mode::Full)];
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
    // Avoid a tall flash for a clock update and an edit far below it.
    // Cap the transaction at two scans, even for fragmented glyphs.
    if can_split && runs.len() > 1 && bounds.area() > W * H / 8 {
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
        if let Some((a, b)) = best {
            return vec![(a, mode), (b, mode)];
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
        )]
    } else {
        vec![(bounds, mode)]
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
            [(corner, Mode::Partial)]
        );
        assert_eq!(
            plan(&old, &next, Refresh::Hint, true),
            [(corner, Mode::Full)]
        );
        assert_eq!(
            plan(&old, &old, Refresh::Clean, true),
            [(Rect::SCREEN, Mode::Initialize)]
        );
    }
    #[test]
    fn two_bands_or_large_redraw() {
        let old = vec![0; STRIDE * H];
        let mut next = old.clone();
        next[0..120].fill(17);
        next[850 * STRIDE + 620..850 * STRIDE + 641].fill(255);
        let updates = plan(&old, &next, Refresh::Edit, true);
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].0.width, 120);
        assert_eq!(updates[1].0.width, 21);
        assert_eq!(
            plan(&old, &next, Refresh::Standard, false),
            [(Rect::SCREEN, Mode::Full)]
        );
        next.fill(255);
        assert_eq!(
            plan(&old, &next, Refresh::Edit, true),
            [(Rect::SCREEN, Mode::Full)]
        );
        assert_eq!(
            plan(&[], &next, Refresh::Edit, true),
            [(Rect::SCREEN, Mode::Full)]
        );
    }
}
