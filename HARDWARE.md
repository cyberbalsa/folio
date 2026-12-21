# EY21 preview 1 hardware results

One first-generation 256 MiB Wi-Fi Paperwhite running stock 5.6.1.1 was tested. Other Celeste variants are unverified. The same executable and menu arguments were invoked directly on the Kindle. The KUAL UI was not operated by hand during this test.

## Boot and recovery

1. Check installation read the device's Papyrus voltage, selected the local waveform pair, validated the WBF CRC and checked the WRF header and tables.
2. With jumping disabled, the driver staged and verified all 6,162,545 bytes of the personalized image, cleared staging and unloaded on stock Linux.
3. The five-minute action started Linux 6.18.69. The supervisor sampled at uptime 24, 84, 144, 204, 264 and 300 seconds. The last five samples reported the compositor ready. The kernel taint value stayed at zero. The panel completed five paints by the last sample. The trial was idle, with the light at zero. No physical touch sequence or manual assessment of ghosting was recorded.
4. The reader automatically returned to stock USB mass storage. A host USB reset re-exposed the ejected volume to read the report. The eight installed operational files matched the release. The existing 128 MiB ext4 state image had the clean flag set and required no journal replay. The test did not replace it. Fresh state creation was checked in an isolated host fixture.
5. The two-hour option uses the same kernel, loader and root filesystem with a different deadline. It has not had a two-hour run of this release candidate.

| Counter | At 84 seconds | At 300 seconds |
| --- | ---: | ---: |
| CPU governor | ondemand | ondemand |
| CPU frequency | 160 MHz | 160 MHz |
| Memory available | 182,508 KiB | 182,508 KiB |
| Swap free | 49,148 KiB | 49,148 KiB |
| Panel rails | off | off |
| Wi-Fi power | off | off |
| Completed paints | 2 | 5 |

The gauge reported about 61 mA of net battery discharge in the idle samples. This is a short observation on one reader, with a cable attached. It does not measure USB input power or predict runtime.

## Regression to avoid

The first internal candidate rebooted before reaching the desktop. ARM32 maps two 1 MiB sections starting at the section containing the appended device tree. A 2 MiB blank waveform slot alone overflowed this range. The released slot is 1.5 MiB. In the verified image the tree starts 380,016 bytes into the section, occupies 1,588,225 bytes and leaves 128,911 bytes of headroom. The build, packager and loader each check this constraint. The unfilled panel slot and invalid voltage sentinel are replaced only in RAM.
