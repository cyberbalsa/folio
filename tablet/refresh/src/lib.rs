//! Non-executable, bounded refresh recipes. Pixel 0 is white, 255 is black.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::Read,
    num::NonZeroU32,
    path::{Path, PathBuf},
};
const WIDTH: usize = 758;
const HEIGHT: usize = 1024;
const PITCH: usize = 768;
const BYTES: usize = HEIGHT * PITCH;
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Name(String);
impl Name {
    pub fn parse(s: &str) -> Result<Self> {
        ensure!(
            !s.is_empty()
                && s.len() <= 96
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && !s.starts_with('.'),
            "Invalid profile name"
        );
        Ok(Self(s.into()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
#[derive(Debug, Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}
impl Rect {
    fn new(x: usize, y: usize, w: usize, h: usize) -> Result<Self> {
        ensure!(
            x < WIDTH && y < HEIGHT && w > 0 && h > 0 && w <= WIDTH - x && h <= HEIGHT - y,
            "Area outside panel"
        );
        Ok(Self { x, y, w, h })
    }
}
#[derive(Debug, Clone, Copy, Default)]
enum Area {
    #[default]
    Damage,
    Full,
    Box(Rect),
}
#[derive(Debug, Clone, Copy)]
enum Pass {
    Invert,
    White,
    Black,
    Fade(u8),
}
#[derive(Debug, Clone, Default)]
pub struct Recipe {
    period: Option<NonZeroU32>,
    area: Area,
    passes: Vec<Pass>,
    clean: bool,
}
impl Recipe {
    pub fn parse(text: &str) -> Result<Self> {
        ensure!(text.len() <= 1024, "Recipe exceeds 1 KiB");
        let mut recipe = Self::default();
        let mut area = false;
        for line in text.lines() {
            let args: Vec<_> = line
                .split('#')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            match args.as_slice() {
                [] => continue,
                ["every", n] if recipe.period.is_none() => recipe.period = Some(n.parse()?),
                ["area", a @ ..] if !area => {
                    area = true;
                    recipe.area = match a {
                        ["full"] => Area::Full,
                        ["damage"] => Area::Damage,
                        [x, y, w, h] => {
                            Area::Box(Rect::new(x.parse()?, y.parse()?, w.parse()?, h.parse()?)?)
                        }
                        _ => bail!("Invalid area"),
                    };
                }
                ["clean"] if !recipe.clean => recipe.clean = true,
                ["white"] => recipe.passes.push(Pass::White),
                ["black"] => recipe.passes.push(Pass::Black),
                ["invert"] => recipe.passes.push(Pass::Invert),
                ["fade", v] => {
                    let pct = v.parse()?;
                    ensure!((1..=100).contains(&pct), "Fade must be 1–100");
                    recipe.passes.push(Pass::Fade(pct))
                }
                _ => bail!("Unknown or repeated refresh instruction"),
            }
            ensure!(
                recipe.passes.len() <= 2,
                "Only two intermediate images allowed"
            );
        }
        ensure!(
            recipe.passes.is_empty() && !recipe.clean || recipe.period.is_some(),
            "Missing every"
        );
        Ok(recipe)
    }
    pub fn applies(&self, turn: u32) -> bool {
        self.period.is_some_and(|n| turn.is_multiple_of(n.get()))
    }
    pub fn clean(&self) -> bool {
        self.clean
    }
    pub fn frames(
        &self,
        previous: &[u8],
        next: &[u8],
        mut display: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            previous.len() == BYTES && next.len() == BYTES,
            "Invalid framebuffer"
        );
        if self.passes.is_empty() {
            return Ok(());
        }
        let mut scratch = previous.to_vec();
        for pass in &self.passes {
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let i = y * PITCH + x;
                    let selected = match self.area {
                        Area::Damage => previous[i] != next[i],
                        Area::Full => true,
                        Area::Box(r) => x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h,
                    };
                    if selected {
                        scratch[i] = match *pass {
                            Pass::White => 0,
                            Pass::Black => 255,
                            Pass::Invert => 255 - scratch[i],
                            Pass::Fade(pct) => {
                                ((u32::from(scratch[i] / 17) * (100 - u32::from(pct)) + 50) / 100
                                    * 17) as u8
                            }
                        };
                    }
                }
            }
            display(&scratch)?;
        }
        Ok(())
    }
}
fn read(path: &Path) -> Result<Recipe> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected a regular file"
    );
    let mut s = String::new();
    fs::File::open(path)?.take(1025).read_to_string(&mut s)?;
    Recipe::parse(&s)
}
fn dirs() -> impl Iterator<Item = PathBuf> {
    folio_core::data_dirs()
        .into_iter()
        .map(|p| p.join("folio/refresh"))
}
pub fn names() -> Vec<Name> {
    let mut list: Vec<_> = dirs()
        .filter_map(|d| fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_suffix(".ink")
                .and_then(|s| Name::parse(s).ok())
        })
        .collect();
    list.sort();
    list.dedup();
    list
}
pub fn selected() -> Name {
    fs::read_to_string(folio_core::config().join("folio/refresh-default"))
        .ok()
        .and_then(|s| Name::parse(s.trim()).ok())
        .unwrap_or_else(|| Name("standard".into()))
}
pub fn named(name: &Name) -> Result<Recipe> {
    let path = dirs()
        .map(|d| d.join(format!("{}.ink", name.0)))
        .find(|p| p.exists())
        .context("Missing refresh profile")?;
    read(&path)
}
pub fn resolve(app: Option<&Name>, hint: Option<&Name>) -> Recipe {
    if let Some(name) = app {
        let path = folio_core::config()
            .join("folio/refresh/apps")
            .join(format!("{}.ink", name.0));
        if let Ok(r) = read(&path) {
            return r;
        }
    }
    hint.and_then(|n| named(n).ok())
        .or_else(|| named(&selected()).ok())
        .unwrap_or_default()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_scripts() {
        for text in [
            "every 0",
            "invert",
            "every 3\nwhite\nblack\ninvert",
            "area 757 0 2 1",
            "every 1\nfade 101",
            "exec shell",
            "every 2\nevery 3",
        ] {
            assert!(Recipe::parse(text).is_err());
        }
        assert!(Name::parse("../escape").is_err());
    }
    #[test]
    fn region_preserves_outside_and_padding() {
        let r = Recipe::parse("every 2\narea 1 0 2 1\ninvert\nfade 50").unwrap();
        assert!(!r.applies(1) && r.applies(2));
        let mut count = 0;
        r.frames(&vec![0; BYTES], &vec![255; BYTES], |p| {
            assert_eq!(p[0], 0);
            assert_eq!(p[1], if count == 0 { 255 } else { 136 });
            assert!(p[3..].iter().all(|v| *v == 0));
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 2);
    }
}
