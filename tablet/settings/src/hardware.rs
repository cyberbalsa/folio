use anyhow::{Context, Result, ensure};
use std::{fs, path::Path, process::Command};
pub const INTERVAL: &str = "/sys/module/epdc_ey21/parameters/clean_every";
const LIGHT: &str = "/sys/class/backlight/frontlight";
pub fn pref(name: &str) -> String {
    fs::read_to_string(folio_core::config().join("folio").join(name))
        .unwrap_or_default()
        .trim()
        .into()
}
pub fn save(name: &str, value: &str) -> Result<()> {
    folio_core::write_state(&folio_core::config().join("folio").join(name), value)
}
fn number(path: &Path) -> Result<u32> {
    Ok(fs::read_to_string(path)?.trim().parse()?)
}
pub fn brightness() -> Result<(u32, u32)> {
    let base = Path::new(LIGHT);
    let max = number(&base.join("max_brightness"))?;
    let value = number(&base.join("brightness"))?;
    ensure!(
        max > 0 && max <= 255 && value <= max,
        "Unexpected frontlight range"
    );
    Ok((value, max))
}
pub fn percent() -> Result<u32> {
    let (value, max) = brightness()?;
    Ok((value * 100 + max / 2) / max)
}
pub fn level(percent: u32, max: u32) -> Result<u32> {
    ensure!(
        percent <= 100 && (1..=255).contains(&max),
        "Invalid light level"
    );
    Ok((percent * max + 50) / 100)
}
pub fn light(value: u32) -> Result<()> {
    ensure!(
        run("pw1-frontlight", &["set", &value.to_string()])?,
        "Cannot change frontlight"
    );
    Ok(())
}
pub fn set_light(pct: u32) -> Result<()> {
    let (_, max) = brightness().context("Frontlight unavailable")?;
    light(level(pct, max)?)?;
    save("brightness", &pct.to_string())
}
pub fn run(program: &str, args: &[&str]) -> Result<bool> {
    Ok(Command::new(program).args(args).output()?.status.success())
}
pub fn link_up(iface: &str) -> Option<bool> {
    let flags = fs::read_to_string(format!("/sys/class/net/{iface}/flags")).ok()?;
    Some(u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16).ok()? & 1 != 0)
}
pub fn link(iface: &str, on: bool) -> Result<()> {
    let state = if on { "up" } else { "down" };
    ensure!(
        run("ip", &["link", "set", "dev", iface, state])?,
        "Cannot set {iface} {state}"
    );
    ensure!(link_up(iface) == Some(on), "Link change failed");
    Ok(())
}
pub fn usb(mode: &str) -> Result<()> {
    ensure!(matches!(mode, "on" | "awake" | "off"));
    link("usb0", mode != "off")?;
    save("usb", mode)
}
pub fn apply() {
    if let Ok(pct) = pref("brightness").parse::<u32>() {
        let result = brightness().and_then(|(_, max)| light(level(pct, max)?));
        if let Err(e) = result {
            eprintln!("frontlight: {e}");
        }
    }
    if pref("usb") == "off"
        && let Err(e) = link("usb0", false)
    {
        eprintln!("usb: {e}");
    }
    if link_up("wlan0").is_some()
        && let Err(e) = crate::wifi::power(false)
    {
        eprintln!("radio: {e}");
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn light_range() {
        assert_eq!(level(0, 255).unwrap(), 0);
        assert_eq!(level(50, 255).unwrap(), 128);
        assert_eq!(level(100, 255).unwrap(), 255);
        assert!(level(101, 255).is_err());
        assert!(level(100, 0).is_err());
    }
}
