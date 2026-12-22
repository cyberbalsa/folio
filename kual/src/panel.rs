//! Use only the current device's Papyrus voltage and the stock waveform pair.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

// Early ARM32 maps two 1 MiB sections starting at the rounded-down
// DT address. This leaves room for the offset and the rest of the DTB.
const CAPACITY: usize = 1536 << 10;
const HEADER: usize = 48;
const MODES: usize = 8;
const VCOM: [u8; 4] = 0xf013_ca1bu32.to_be_bytes();
const TIMEOUT: [u8; 4] = 0xf013_ad1eu32.to_be_bytes();
const SLOT: [u8; 4] = 0xf013_ab1eu32.to_be_bytes();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionDuration {
    Trial,
    Untimed,
}

impl SessionDuration {
    pub const fn seconds(self) -> u32 {
        match self {
            Self::Trial => 360,
            Self::Untimed => 0,
        }
    }
}

#[derive(Debug, PartialEq)]
struct Microvolts(u32);

impl Microvolts {
    fn from_millivolts(raw: &str) -> Result<Self> {
        let mv = raw.trim().parse::<u32>()?;
        ensure!(
            (500..=3500).contains(&mv) && mv.is_multiple_of(10),
            "invalid VCOM"
        );
        Ok(Self(mv * 1000))
    }
}

fn index(bytes: &[u8], at: usize) -> Result<usize> {
    let cell = bytes.get(at..at + 8).context("short waveform index")?;
    Ok(u64::from_le_bytes(cell.try_into()?).try_into()?)
}

fn validate(wbf: &[u8], wrf: &[u8]) -> Result<()> {
    ensure!(
        (HEADER + 2..=CAPACITY).contains(&wrf.len()) && wbf.len() >= HEADER,
        "panel file size"
    );
    let mut crc = crc32fast::Hasher::new();
    crc.update(&[0; 4]);
    crc.update(&wbf[4..]);
    ensure!(
        crc.finalize().to_le_bytes() == wbf[..4]
            && wbf.len() == u32::from_le_bytes(wbf[4..8].try_into()?) as usize,
        "panel CRC or size"
    );
    ensure!(wrf[16] == 18 && wrf[37] == 7, "unsupported waveform mode");
    let temps = usize::from(wrf[38]) + 1;
    let base = HEADER + temps + 1;
    ensure!(
        wrf.len() > base && wbf.len() > base && wrf[..base] == wbf[..base],
        "panel files disagree"
    );
    ensure!(
        temps >= 2
            && wrf[HEADER..base - 1]
                .windows(2)
                .all(|w| (w[0] as i8) < (w[1] as i8)),
        "temperature bounds"
    );
    let data = &wrf[base..];
    for m in 0..MODES {
        let table = index(data, 8 * m)?;
        ensure!(
            (MODES * 8..data.len()).contains(&table) && table.is_multiple_of(8),
            "mode offset"
        );
        for t in 0..temps {
            let offset = index(data, table + 8 * t)?;
            ensure!(
                (MODES * 8..data.len()).contains(&offset) && offset.is_multiple_of(8),
                "temperature offset"
            );
        }
    }
    Ok(())
}

fn slot(dtb: &[u8], tag: [u8; 4]) -> Result<usize> {
    let mut hits = dtb
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, chunk)| **chunk == tag);
    let at = hits.next().context("missing DT slot")?.0 * 4;
    ensure!(hits.next().is_none(), "ambiguous DT slot");
    Ok(at)
}

fn populate(dtb: &mut [u8], voltage: Microvolts, wrf: &[u8]) -> Result<()> {
    let v = slot(dtb, VCOM)?;
    let w = slot(dtb, SLOT)?;
    ensure!(
        wrf.len() <= CAPACITY
            && dtb
                .get(w + 4..w + 4 + CAPACITY)
                .is_some_and(|bytes| bytes.iter().all(|&b| b == 0)),
        "invalid DT blank"
    );
    dtb[v..v + 4].copy_from_slice(&voltage.0.to_be_bytes());
    dtb[w..w + 4].copy_from_slice(&(wrf.len() as u32).to_be_bytes());
    dtb[w + 4..w + 4 + wrf.len()].copy_from_slice(wrf);
    Ok(())
}

fn set_timeout(dtb: &mut [u8], duration: SessionDuration) -> Result<()> {
    let timeout = slot(dtb, TIMEOUT)?;
    dtb[timeout..timeout + 4].copy_from_slice(&duration.seconds().to_be_bytes());
    Ok(())
}

pub fn personalize(image: &mut [u8], duration: SessionDuration) -> Result<()> {
    ensure!(image.len() >= 88 && image[36..40] == 0x016f2818u32.to_le_bytes());
    let start = u32::from_le_bytes(image[40..44].try_into()?);
    let end = u32::from_le_bytes(image[44..48].try_into()?);
    let zsize = end.checked_sub(start).context("zImage length")? as usize;
    ensure!(
        image.len() <= (zsize & !0xf_ffff) + (2 << 20),
        "DTB exceeds ARM early mapping"
    );
    let dtb = image.get_mut(zsize..).context("DTB missing")?;
    ensure!(
        dtb.len() >= 40
            && dtb[..4] == 0xd00d_feedu32.to_be_bytes()
            && dtb[4..8] == (dtb.len() as u32).to_be_bytes()
    );
    set_timeout(dtb, duration)?;
    let mv = fs::read_to_string("/sys/bus/i2c/devices/1-0068/papyrus_vcom_voltage")?;
    let voltage = Microvolts::from_millivolts(&mv)?;
    let id = fs::read_to_string("/var/local/eink/panel/panel_id")?;
    let id = id.trim();
    ensure!(
        (1..=96).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_'),
        "invalid panel identifier"
    );
    let read = |ext: &str| -> Result<Vec<u8>> {
        let path = Path::new("/var/local/eink/waveforms").join(format!("{id}.{ext}"));
        let meta = fs::metadata(&path)?;
        ensure!(meta.is_file() && meta.len() <= CAPACITY as u64);
        Ok(fs::read(path)?)
    };
    let wrf = read("wrf")?;
    validate(&read("wbf")?, &wrf)?;
    populate(dtb, voltage, &wrf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voltage_units_and_limits() {
        assert_eq!(
            Microvolts::from_millivolts("1700\n").unwrap(),
            Microvolts(1_700_000)
        );
        for bad in ["", "-10", "499", "1254", "3501", "1700000"] {
            assert!(Microvolts::from_millivolts(bad).is_err());
        }
    }

    #[test]
    fn rejects_corrupt_pair_and_offsets() {
        let mut wbf = vec![0; 80];
        wbf[4..8].copy_from_slice(&80u32.to_le_bytes());
        wbf[16] = 18;
        wbf[37] = 7;
        wbf[38] = 1;
        wbf[49] = 25;
        let crc = crc32fast::hash(&wbf);
        wbf[..4].copy_from_slice(&crc.to_le_bytes());
        let mut wrf = wbf[..51].to_vec();
        for offset in [64u64; 8].into_iter().chain([80, 88, 0, 0]) {
            wrf.extend(offset.to_le_bytes());
        }
        assert!(validate(&wbf, &wrf).is_ok());
        wrf[51] = 255;
        assert!(validate(&wbf, &wrf).is_err());
        wrf[51] = 64;
        wrf[18] = 2;
        assert!(validate(&wbf, &wrf).is_err());
        wrf[18] = 0;
        wbf[79] = 1;
        assert!(validate(&wbf, &wrf).is_err());
        assert!(validate(&[], &[]).is_err());
    }

    #[test]
    fn only_fills_a_blank_once() {
        let mut dtb = [VCOM, SLOT].concat();
        dtb.resize(8 + CAPACITY, 0);
        populate(&mut dtb, Microvolts(1_500_000), b"test").unwrap();
        assert_eq!(&dtb[8..12], b"test");
        assert_eq!(&dtb[..4], &1_500_000u32.to_be_bytes());
        assert!(populate(&mut dtb, Microvolts(1_700_000), b"new").is_err());
    }

    #[test]
    fn session_durations_patch_timeout_slot() {
        for (duration, expected) in [
            (SessionDuration::Trial, 360u32),
            (SessionDuration::Untimed, 0),
        ] {
            let mut dtb = [VCOM, TIMEOUT, SLOT].concat();
            set_timeout(&mut dtb, duration).unwrap();
            assert_eq!(&dtb[4..8], &expected.to_be_bytes());
        }
    }
}
