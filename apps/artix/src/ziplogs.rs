//! `artix ziplogs`: bundles `play.log`, the other logs and the settings
//! files into a single `.zip` with the Windows username stripped out, for
//! bug reports. Saves are never included.
//!
//! Ported from gamingwithhomie/artix (`apps/artix/src/ziplogs.rs`,
//! GPL-3.0-or-later, main at 459db13), with the paths of the GIMZZY package
//! (`%APPDATA%\GimzzyArtix`).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

fn sanitize_text(input: &str) -> String {
    let mut out = input.to_owned();
    if let Ok(user) = std::env::var("USERNAME") {
        if user.len() >= 2 {
            out = out.replace(&format!("C:\\Users\\{user}"), "C:\\Users\\<user>");
            out = out.replace(&format!("c:\\users\\{user}"), "c:\\users\\<user>");
            out = out.replace(&format!("C:/Users/{user}"), "C:/Users/<user>");
        }
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Writes a standard uncompressed (Store) ZIP file containing `(name, bytes)` entries.
fn write_zip(dest: &Path, entries: &[(String, Vec<u8>)]) -> Result<()> {
    let mut f = File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut central = Vec::new();
    let mut offset = 0u32;

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;

        // Local file header
        let mut local = Vec::with_capacity(30 + name_bytes.len());
        local.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        local.extend_from_slice(&20u16.to_le_bytes()); // version needed
        local.extend_from_slice(&0u16.to_le_bytes()); // flags
        local.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        local.extend_from_slice(&0u16.to_le_bytes()); // mod time
        local.extend_from_slice(&0u16.to_le_bytes()); // mod date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes()); // extra len
        local.extend_from_slice(name_bytes);

        f.write_all(&local)?;
        f.write_all(data)?;

        // Central directory header
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method = Store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);

        offset = offset.wrapping_add((local.len() + data.len()) as u32);
    }

    let cd_offset = offset;
    let cd_size = central.len() as u32;
    f.write_all(&central)?;

    // End of central directory record
    let count = entries.len() as u16;
    f.write_all(&0x0605_4B50u32.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&count.to_le_bytes())?;
    f.write_all(&cd_size.to_le_bytes())?;
    f.write_all(&cd_offset.to_le_bytes())?;
    f.write_all(&0u16.to_le_bytes())?;
    Ok(())
}

/// The folder holding `logs\` and `data\`: beside `ARTIX_DATA_DIR` when the
/// launcher set it, else `%APPDATA%\GimzzyArtix`.
fn home_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("ARTIX_DATA_DIR") {
        return Path::new(&d).parent().map(Path::to_path_buf);
    }
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("GimzzyArtix"))
}

pub fn run() -> Result<()> {
    let exe = std::env::current_exe().context("locating artix.exe")?;
    let bin_dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let root = bin_dir.parent().unwrap_or(bin_dir);
    let home = home_dir().unwrap_or_else(|| root.to_path_buf());

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add_file = |zip_name: String, path: &Path| {
        if let Ok(text) = fs::read_to_string(path) {
            entries.push((zip_name, sanitize_text(&text).into_bytes()));
        }
    };

    // 1. logs\*.log (play.log among them)
    let mut seen = std::collections::HashSet::new();
    let log_dirs = [home.join("logs"), root.join("logs"), bin_dir.join("logs")];
    for dir in &log_dirs {
        if let Ok(rd) = fs::read_dir(dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("log")) {
                    if let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
                        let zip_name = format!("logs/{name}");
                        if seen.insert(zip_name.clone()) {
                            add_file(zip_name, &p);
                        }
                    }
                }
            }
        }
    }

    // 2. options.ini, controls.ini and bindings.ini
    for (dir, name) in [(root, "options.ini"), (root, "controls.ini"), (bin_dir, "bindings.ini"), (bin_dir, "controls.ini")] {
        let p = dir.join(name);
        if p.is_file() {
            add_file(name.to_owned(), &p);
        }
    }

    // 3. data\<title>\crashes.log and settings.ini only (never the saves)
    let data_dir = std::env::var_os("ARTIX_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| home.join("data"));
    if let Ok(rd) = fs::read_dir(&data_dir) {
        for ent in rd.flatten() {
            let sub = ent.path();
            if sub.is_dir() {
                let title_id = sub.file_name().unwrap_or_default().to_string_lossy();
                for fname in ["crashes.log", "settings.ini"] {
                    let p = sub.join(fname);
                    if p.is_file() {
                        add_file(format!("data/{title_id}/{fname}"), &p);
                    }
                }
            }
        }
    }

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let out_dir = if home.join("logs").is_dir() { home.join("logs") } else { home.clone() };
    fs::create_dir_all(&out_dir).ok();
    let zip_path = out_dir.join(format!("artix-logs-{stamp}.zip"));
    write_zip(&zip_path, &entries)?;

    for (name, _) in &entries {
        println!("in the zip: {name}");
    }
    if entries.is_empty() {
        println!("No log files found yet.");
    }
    let kb = fs::metadata(&zip_path).map_or(0, |m| m.len()).div_ceil(1024);
    println!("Logs zipped ({kb} KB, Windows username stripped): {}", zip_path.display());
    Ok(())
}
