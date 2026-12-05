//! "Send to" menu entries: right-click a file or folder, pick a device. Windows gets one shortcut per
//! device in the Send to folder, plus "QuicDrop - Get a link" (a one-off download link for an unpaired device); Linux gets Nautilus scripts and a KDE/Dolphin service menu. Run
//! `qd sendto install` again whenever devices change (the Windows receiver also does it by itself).

use anyhow::{Context, Result};
use quicdrop_core::{Identity, Peers};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

const PREFIX: &str = "QuicDrop - ";
#[cfg(windows)]
const LINK_ENTRY: &str = "QuicDrop - Get a link.lnk";

pub fn install(dir: &Path, id: &Identity) -> Result<usize> {
    let names: Vec<String> = Peers::load(dir, &id.fingerprint)?.all().iter().map(|(n, _)| n.to_string()).collect();
    let exe = std::env::current_exe().context("cannot find qd itself")?;
    platform(&names, &exe, true)?;
    Ok(names.len())
}

pub fn remove(dir: &Path, id: &Identity) -> Result<()> {
    let _ = (dir, id);
    platform(&[], &std::env::current_exe()?, false)
}

#[cfg(windows)]
fn platform(names: &[String], exe: &Path, link: bool) -> Result<()> {
    windows(names, exe, link)
}

#[cfg(unix)]
fn platform(names: &[String], exe: &Path, _link: bool) -> Result<()> {
    linux(names, exe)
}

#[cfg(not(any(windows, unix)))]
fn platform(_: &[String], _: &Path, _: bool) -> Result<()> {
    anyhow::bail!("Send to entries are not supported on this system")
}

#[cfg(windows)]
fn windows(names: &[String], exe: &Path, link: bool) -> Result<()> {
    let folder = PathBuf::from(std::env::var("APPDATA").context("no APPDATA")?).join("Microsoft/Windows/SendTo");
    std::fs::create_dir_all(&folder)?;
    for entry in std::fs::read_dir(&folder)?.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let wanted = names.iter().any(|n| file == format!("{PREFIX}{n}.lnk")) || (link && file == LINK_ENTRY);
        if file.starts_with(PREFIX) && file.ends_with(".lnk") && !wanted {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    if names.is_empty() && !link {
        return Ok(());
    }
    // Device names are [a-z0-9_-], so they are safe to put inside the script.
    let mut script = String::from("$s = New-Object -ComObject WScript.Shell\n");
    for name in names {
        let lnk = folder.join(format!("{PREFIX}{name}.lnk"));
        script += &format!(
            "$l = $s.CreateShortcut('{}'); $l.TargetPath = '{}'; $l.Arguments = 'send --pause {name}'; $l.IconLocation = '{},0'; $l.Description = 'Send with QuicDrop to {name}'; $l.Save()\n",
            lnk.display(), exe.display(), exe.display()
        );
    }
    if link {
        // Not a device name (those have no spaces), so it cannot clash with one. One file at a time.
        script += &format!(
            "$l = $s.CreateShortcut('{}'); $l.TargetPath = '{}'; $l.Arguments = 'share --pause'; $l.IconLocation = '{},0'; $l.Description = 'Get a one-off download link for a file (for a device that is not paired)'; $l.Save()
",
            folder.join(LINK_ENTRY).display(), exe.display(), exe.display()
        );
    }
    let out = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).output().context("cannot run powershell")?;
    anyhow::ensure!(out.status.success(), "could not write the Send to shortcuts: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(())
}

#[cfg(unix)]
fn linux(names: &[String], exe: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let share = dirs::data_dir().context("no data directory")?;
    // Nautilus (GNOME Files), Nemo and Caja all run executable scripts from here with the selection as arguments.
    let scripts = share.join("nautilus/scripts");
    std::fs::create_dir_all(&scripts)?;
    for entry in std::fs::read_dir(&scripts)?.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if file.starts_with(PREFIX) && !names.iter().any(|n| file == format!("{PREFIX}{n}")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    for name in names {
        let path = scripts.join(format!("{PREFIX}{name}"));
        std::fs::write(&path, format!("#!/bin/sh\nexec '{}' send --pause {name} \"$@\"\n", exe.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    // Dolphin (KDE) service menu.
    let menus = share.join("kio/servicemenus");
    std::fs::create_dir_all(&menus)?;
    let desktop = menus.join("quicdrop.desktop");
    if names.is_empty() {
        let _ = std::fs::remove_file(desktop);
    } else {
        let mut text = format!("[Desktop Entry]\nType=Service\nMimeType=all/all;\nActions={};\nX-KDE-Submenu=Send with QuicDrop\n", names.iter().map(|n| format!("qd-{n}")).collect::<Vec<_>>().join(";"));
        for name in names {
            text += &format!("\n[Desktop Action qd-{name}]\nName={name}\nExec='{}' send --pause {name} %F\nIcon=network-transmit\n", exe.display());
        }
        std::fs::write(desktop, text)?;
    }
    Ok(())
}
