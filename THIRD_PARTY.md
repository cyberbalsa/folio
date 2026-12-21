# License and source guide

Original Folio applications, the compositor, e-paper protocol, KUAL loader and utilities are distributed under the MIT license in LICENSE. Copyright 2026 cyberbalsa and Folio contributors. This license applies to the project's original work wherever another license is not specified.

The downloadable system combines independently licensed programs. Keep the following notices and source materials with any redistribution.

* Linux, its EY21 additions, the legacy handoff module and its C client are GPL-2.0-only unless a file says otherwise. See chainload/COPYING and the SPDX identifiers. The EPDC port credits Freescale, Amazon and AKoo7's kindle-d01200-mainline-port. The module builds against Amazon's published Linux 2.6.31 source. No Amazon operating system image, bootloader, KUAL program, radio calibration, panel voltage or waveform is included.
* Buildroot, BusyBox and the remaining Linux programs keep their upstream licenses. The local pw1-tools package is GPL-2.0-only. See the release's buildroot-packages archive for the target manifest, notices and source packages, and the separate Buildroot source and this tree's chroot directory for the build scripts. Buildroot's external compiler is a build prerequisite, available from the Bootlin URL in the manifest. The GCC runtime libraries use the GCC Runtime Library Exception. The musl C library is MIT licensed, with additional notices in its COPYRIGHT file.
* Rust dependencies, including Smithay, fltk-rs, FLTK and their embedded sources, retain their individual terms. See rust-packages.tar.gz, the Cargo lock files and each package's license files. FLTK uses the GNU Library General Public License with the FLTK exceptions.
* Atkinson Hyperlegible, Next and Mono are supplied under the SIL Open Font License. Their notices are in tablet/root/usr/share/fonts and in the installed fonts directories.

The corresponding sources, licenses and build instructions for each release are available alongside its device ZIP and tagged source tree at https://github.com/cyberbalsa/folio/releases. See BUILD.md. This independent project is unaffiliated with Amazon, the Braille Institute and the KUAL developers.
