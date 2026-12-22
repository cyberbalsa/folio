//! Optional per-device AR6003 Wi-Fi board-data personalization.
//! Mirrors `emu/chainload/extract_radio.py` (Lab126 ar6000_softmac_update / calculate_crc).
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};

const STOCK_CAL: &str =
    "/opt/ar6k/target/AR6003/hw2.1.1/bin/yoshime3/celeste/wfo/AR6003_wfo_calfile.bin";
const MAC_SOURCES: [&str; 2] = ["/proc/mac_addr", "/sys/class/net/wlan0/address"];
const DEST_DIR: &str = "/mnt/us/folio/firmware";
const MAC_OFFSET: usize = 0x16;
const CHECKSUM_OFFSET: usize = 4;
const CHECKSUM_BYTES: usize = 1024;

pub fn parse_mac(raw: &str) -> Result<[u8; 6]> {
    let trimmed = raw.trim();
    let mut mac = [0u8; 6];
    if trimmed.len() == 12 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        for (i, slot) in mac.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&trimmed[2 * i..2 * i + 2], 16)?;
        }
    } else if trimmed.len() == 17 {
        let mut parts = trimmed.split(':');
        for slot in &mut mac {
            let octet = parts.next().context("short MAC address")?;
            ensure!(
                octet.len() == 2 && octet.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid MAC octet"
            );
            *slot = u8::from_str_radix(octet, 16)?;
        }
        ensure!(parts.next().is_none(), "trailing MAC data");
    } else {
        bail!("invalid MAC format");
    }
    ensure!(
        mac[0] & 1 == 0 && mac.iter().any(|&b| b != 0),
        "expected unicast non-zero MAC"
    );
    Ok(mac)
}

pub fn personalize(data: &[u8], mac: [u8; 6]) -> Result<Vec<u8>> {
    ensure!(
        matches!(data.len(), 1792 | 2048),
        "unexpected AR6003 board file size"
    );
    ensure!(
        mac[0] & 1 == 0 && mac.iter().any(|&b| b != 0),
        "expected unicast non-zero MAC"
    );
    let mut output = data.to_vec();
    output[MAC_OFFSET..MAC_OFFSET + 6].copy_from_slice(&mac);
    output[CHECKSUM_OFFSET..CHECKSUM_OFFSET + 2].fill(0);
    let mut checksum = 0xffffu16;
    for &chunk in output[..CHECKSUM_BYTES].as_chunks::<2>().0 {
        checksum ^= u16::from_le_bytes(chunk);
    }
    output[CHECKSUM_OFFSET..CHECKSUM_OFFSET + 2].copy_from_slice(&checksum.to_le_bytes());
    Ok(output)
}

pub fn verify_checksum(data: &[u8]) -> bool {
    if !matches!(data.len(), 1792 | 2048) {
        return false;
    }
    let mut checksum = 0xffffu16;
    for &chunk in data[..CHECKSUM_BYTES].as_chunks::<2>().0 {
        checksum ^= u16::from_le_bytes(chunk);
    }
    checksum == 0
}

fn stage_from(cal_path: &Path, mac_paths: &[&Path], dest_dir: &Path) -> Result<bool> {
    if !cal_path.try_exists()? {
        return Ok(false);
    }
    let meta = fs::metadata(cal_path)?;
    ensure!(
        meta.is_file() && matches!(meta.len(), 1792 | 2048),
        "unexpected AR6003 board file"
    );
    let mut mac = None;
    for path in mac_paths {
        if path.try_exists()? {
            let text = fs::read_to_string(path)?;
            mac = Some(parse_mac(&text)?);
            break;
        }
    }
    let Some(mac) = mac else {
        return Ok(false);
    };
    let data = fs::read(cal_path)?;
    let prepared = personalize(&data, mac)?;
    ensure!(verify_checksum(&prepared), "AR6003 checksum mismatch");

    let dest = dest_dir.join("bdata.bin");
    if dest.try_exists()? && fs::read(&dest).is_ok_and(|existing| existing == prepared) {
        return Ok(true);
    }
    fs::create_dir_all(dest_dir)?;
    let temp = dest_dir.join("bdata.bin.new");
    let result = (|| -> Result<()> {
        let mut out = File::create(&temp)?;
        out.write_all(&prepared)?;
        out.sync_all()?;
        drop(out);
        fs::rename(&temp, &dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    Ok(true)
}

/// Stages validated per-device `bdata.bin` into `/mnt/us/folio/firmware/` if
/// stock calibration and a device MAC address are present.
pub fn stage_optional() -> Result<bool> {
    let mac_paths = [Path::new(MAC_SOURCES[0]), Path::new(MAC_SOURCES[1])];
    stage_from(Path::new(STOCK_CAL), &mac_paths, Path::new(DEST_DIR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_colon_macs() {
        assert_eq!(
            parse_mac("F0A225123456\n").unwrap(),
            [0xf0, 0xa2, 0x25, 0x12, 0x34, 0x56]
        );
        assert_eq!(
            parse_mac("f0:a2:25:12:34:56\n").unwrap(),
            [0xf0, 0xa2, 0x25, 0x12, 0x34, 0x56]
        );
        for bad in [
            "",
            "00:00:00:00:00:00",
            "000000000000",
            "01:02:03:04:05:06",
            "ff:ff:ff:ff:ff:ff",
            "f0:a2:25:12:34",
            "f0-a2-25-12-34-56",
            "zz:a2:25:12:34:56",
        ] {
            assert!(parse_mac(bad).is_err(), "expected failure for {bad:?}");
        }
    }

    #[test]
    fn personalize_matches_ar6003_xor_checksum() {
        for size in [1792usize, 2048usize] {
            let mut raw = vec![0u8; size];
            raw[0] = 0x12;
            raw[1] = 0x34;
            raw[4] = 0xaa;
            raw[5] = 0xbb;
            raw[1022] = 0x56;
            raw[1023] = 0x78;
            raw[size - 1] = 0x99;

            let mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
            let out = personalize(&raw, mac).unwrap();
            assert_eq!(&out[0x16..0x1c], &mac);
            assert!(verify_checksum(&out));

            // Cross-check exact XOR result: 0xffff ^ 0x3412 ^ 0x7856 ^ 0x1102 ^ 0x3322 ^ 0x5544.
            let expected: u16 = 0xffff ^ 0x3412 ^ 0x7856 ^ 0x1102 ^ 0x3322 ^ 0x5544;
            assert_eq!(&out[4..6], &expected.to_le_bytes());
            assert_eq!(out[size - 1], 0x99);
        }

        assert!(personalize(&[0u8; 1024], [0x02, 1, 2, 3, 4, 5]).is_err());
        assert!(personalize(&[0u8; 1792], [0x01, 1, 2, 3, 4, 5]).is_err());
        assert!(personalize(&[0u8; 1792], [0; 6]).is_err());
    }

    #[test]
    fn stage_from_is_optional_and_idempotent() {
        let base = std::env::temp_dir().join(format!("folio-radio-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let cal = base.join("cal.bin");
        let mac1 = base.join("mac_addr");
        let mac2 = base.join("wlan0_addr");
        let out_dir = base.join("firmware");

        // Missing calibration file is non-fatal and produces no output.
        assert!(!stage_from(&cal, &[&mac1, &mac2], &out_dir).unwrap());
        assert!(!out_dir.exists());

        // Present calibration without MAC is also non-fatal.
        fs::write(&cal, vec![0x33u8; 1792]).unwrap();
        assert!(!stage_from(&cal, &[&mac1, &mac2], &out_dir).unwrap());
        assert!(!out_dir.exists());

        // Fallback MAC source works and stages validated bdata.bin.
        fs::write(&mac2, "02:aa:bb:cc:dd:ee\n").unwrap();
        assert!(stage_from(&cal, &[&mac1, &mac2], &out_dir).unwrap());
        let staged = fs::read(out_dir.join("bdata.bin")).unwrap();
        assert_eq!(&staged[0x16..0x1c], &[0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee]);
        assert!(verify_checksum(&staged));

        // Second run is idempotent.
        assert!(stage_from(&cal, &[&mac1, &mac2], &out_dir).unwrap());
        assert_eq!(fs::read(out_dir.join("bdata.bin")).unwrap(), staged);

        let _ = fs::remove_dir_all(&base);
    }
}
