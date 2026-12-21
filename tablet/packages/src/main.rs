//! Graphical catalog and CLI use the same Buildroot Opkg installation.
use anyhow::{Context, Result, ensure};
use fltk::{
    app,
    button::Button,
    enums::{Align, Color, Font, FrameType},
    frame::Frame,
    prelude::*,
    window::Window,
};
use std::{env, process::Command, str::FromStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Package {
    Nano,
    Lua,
    PipeViewer,
}

impl Package {
    const CATALOG: [Self; 3] = [Self::Nano, Self::Lua, Self::PipeViewer];

    fn id(self) -> &'static str {
        match self {
            Self::Nano => "nano",
            Self::Lua => "lua",
            Self::PipeViewer => "pv",
        }
    }

    fn description(self) -> (&'static str, &'static str) {
        match self {
            Self::Nano => ("Nano", "Text editor for the terminal"),
            Self::Lua => ("Lua", "Interactive language and compiler"),
            Self::PipeViewer => ("Pipe Viewer", "Transfer speed and progress in the shell"),
        }
    }

    fn next_action(self, installed: &str) -> Action {
        if installed
            .lines()
            .any(|line| line.split_whitespace().next() == Some(self.id()))
        {
            Action::Remove
        } else {
            Action::Install
        }
    }
}

impl FromStr for Package {
    type Err = anyhow::Error;
    fn from_str(name: &str) -> Result<Self> {
        Self::CATALOG
            .into_iter()
            .find(|p| p.id() == name)
            .context("Not in catalog")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Install,
    Remove,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Install => "Install",
            Self::Remove => "Remove",
        }
    }

    fn reverse(self) -> Self {
        match self {
            Self::Install => Self::Remove,
            Self::Remove => Self::Install,
        }
    }
}

fn opkg(args: &[&str]) -> Result<String> {
    let out = Command::new("opkg")
        .args(["-f", "/etc/opkg/tablet.conf"])
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
fn change(package: Package, action: Action) -> Result<String> {
    let name = package.id();
    match action {
        Action::Remove => opkg(&["remove", name]),
        Action::Install => {
            // Only the built-in catalog may supply packages to this privileged operation.
            let feed = folio_core::data_dirs()
                .into_iter()
                .map(|p| p.join("folio/packages"))
                .find(|p| p == std::path::Path::new("/usr/share/folio/packages"))
                .context("Missing system data path")?;
            ensure!(
                Command::new("sha256sum")
                    .current_dir(&feed)
                    .args(["-c", "SHA256SUMS"])
                    .output()?
                    .status
                    .success(),
                "Package check failed"
            );
            let file = feed.join(format!("{name}.ipk"));
            opkg(&["install", file.to_str().context("Invalid catalog path")?])
        }
    }
}
fn label(x: i32, y: i32, w: i32, h: i32, text: &str, size: i32, bold: bool) {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(text);
    f.set_label_size(size);
    if bold {
        f.set_label_font(Font::HelveticaBold)
    }
    f.set_align(Align::Inside | Align::Left | Align::Wrap | Align::Clip)
}
fn action(x: i32, y: i32, w: i32, text: &str) -> Button {
    let mut b = Button::new(x, y, w, 76, None);
    b.set_label(text);
    b.set_label_size(23);
    b.set_frame(FrameType::BorderBox);
    b.set_color(Color::White);
    b.clear_visible_focus();
    b
}
fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [a] if a == "list" => {
            print!("{}", opkg(&["list-installed"])?);
            return Ok(());
        }
        [a, n] => {
            let action = match a.as_str() {
                "install" => Action::Install,
                "remove" => Action::Remove,
                _ => anyhow::bail!("Expected install or remove"),
            };
            print!("{}", change(n.parse()?, action)?);
            return Ok(());
        }
        [] => (),
        _ => anyhow::bail!("folio-packages [list|install NAME|remove NAME]"),
    };
    let application = app::App::default();
    app::background(255, 255, 255);
    let mut w = Window::new(0, 0, 758, 888, "Packages");
    w.set_xclass("org.folio.packages");
    w.set_border(false);
    w.set_color(Color::White);
    label(42, 20, 500, 85, "Packages", 46, true);
    action(559, 24, 155, "Done").set_callback(|_| app::quit());
    label(
        42,
        123,
        678,
        44,
        "Offline catalog    /    Buildroot + Opkg",
        23,
        false,
    );
    let installed = opkg(&["list-installed"])?;
    for (i, package) in Package::CATALOG.into_iter().enumerate() {
        let y = 212 + i as i32 * 177;
        let (name, desc) = package.description();
        let mut next = package.next_action(&installed);
        label(42, y, 442, 48, name, 32, true);
        label(42, y + 47, 456, 78, desc, 23, false);
        let mut b = action(524, y + 19, 189, next.label());
        b.set_callback(move |b| match change(package, next) {
            Ok(_) => {
                next = next.reverse();
                b.set_label(next.label());
            }
            Err(e) => fltk::dialog::alert_default(&e.to_string()),
        })
    }
    label(
        42,
        754,
        675,
        110,
        "Installed apps appear on Home. Command-line tools are available in Terminal.",
        22,
        false,
    );
    w.end();
    w.show();
    application.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_must_come_from_the_catalog() {
        for package in Package::CATALOG {
            assert_eq!(package.id().parse::<Package>().unwrap(), package);
        }
        assert!("../nano".parse::<Package>().is_err());
        assert!("--help".parse::<Package>().is_err());
    }

    #[test]
    fn installed_names_are_exact_matches() {
        let list = "nano - 9.2\nlua-doc - 1.0\n";
        assert_eq!(Package::Nano.next_action(list), Action::Remove);
        assert_eq!(Package::Lua.next_action(list), Action::Install);
    }
}
