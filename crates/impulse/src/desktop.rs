//! Desktop-launcher self-registration (Linux).
//!
//! On every launch the app writes a `.desktop` entry pointing at its own
//! executable and installs its icon into the user's local data dir, so it
//! shows up in launchers (fuzzel, rofi, wofi, app grids) with zero manual
//! setup. Writes are idempotent — the entry is only touched when the binary
//! moves or the content changes, so the registration self-heals.

use std::path::Path;

const ICON_SVG: &str = include_str!("../assets/impulse.svg");

/// Resolve the XDG local data dir and register there. Silently does nothing
/// when no data dir can be determined.
pub fn register(exe: &Path) -> std::io::Result<()> {
    let Some(data) = dirs::data_local_dir() else {
        return Ok(());
    };
    register_at(
        exe,
        &data.join("applications"),
        &data.join("icons/hicolor/scalable/apps"),
    )
}

/// Write the `.desktop` entry and icon into the given directories.
fn register_at(exe: &Path, apps_dir: &Path, icons_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(apps_dir)?;
    std::fs::create_dir_all(icons_dir)?;

    // Desktop-entry spec: paths containing whitespace must be double-quoted.
    let exe_str = exe.to_string_lossy();
    let exec = if exe_str.contains(' ') {
        format!("\"{exe_str}\"")
    } else {
        exe_str.into_owned()
    };
    let entry = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Impulse\n\
         Comment=Jellyfin music player\n\
         Exec={exec}\n\
         Terminal=false\n\
         Categories=AudioVideo;Audio;Music;Player;\n\
         Keywords=jellyfin;music;player;audio;streaming;\n\
         Icon=impulse\n"
    );

    write_if_changed(&apps_dir.join("impulse.desktop"), entry.as_bytes())?;
    write_if_changed(&icons_dir.join("impulse.svg"), ICON_SVG.as_bytes())
}

/// Write `contents` to `path` only when they differ, so relaunching an app
/// that hasn't moved doesn't churn the disk (or a launcher's mtime-based
/// rescan).
fn write_if_changed(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    match std::fs::read(path) {
        Ok(current) if current == contents => return Ok(()),
        _ => std::fs::write(path, contents)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_case(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "impulse-desktop-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(dir.join("applications")).unwrap();
        std::fs::create_dir_all(dir.join("icons")).unwrap();
        dir
    }

    #[test]
    fn writes_entry_and_icon_and_is_idempotent() {
        let dir = temp_case("write");
        let apps = dir.join("applications");
        let icons = dir.join("icons");
        let exe = Path::new("/home/test/.local/bin/impulse");

        register_at(exe, &apps, &icons).unwrap();

        let entry = std::fs::read_to_string(apps.join("impulse.desktop")).unwrap();
        assert!(entry.contains("Name=Impulse"));
        assert!(entry.contains("Exec=/home/test/.local/bin/impulse"));
        assert!(entry.contains("Icon=impulse"));
        let icon = std::fs::read(icons.join("impulse.svg")).unwrap();
        assert!(icon.starts_with(b"<svg"));

        // Relaunching from the same path rewrites nothing.
        register_at(exe, &apps, &icons).unwrap();
        assert_eq!(
            std::fs::read_to_string(apps.join("impulse.desktop")).unwrap(),
            entry
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn follows_moved_binary() {
        let dir = temp_case("move");
        let apps = dir.join("applications");
        let icons = dir.join("icons");

        register_at(Path::new("/old/impulse"), &apps, &icons).unwrap();
        register_at(Path::new("/new/impulse"), &apps, &icons).unwrap();

        let entry = std::fs::read_to_string(apps.join("impulse.desktop")).unwrap();
        assert!(entry.contains("Exec=/new/impulse"));
        assert!(!entry.contains("/old/impulse"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn quotes_paths_with_spaces() {
        let dir = temp_case("spaces");
        let apps = dir.join("applications");
        let icons = dir.join("icons");

        register_at(Path::new("/home/test/My Apps/impulse"), &apps, &icons).unwrap();

        let entry = std::fs::read_to_string(apps.join("impulse.desktop")).unwrap();
        assert!(entry.contains("Exec=\"/home/test/My Apps/impulse\""));
        std::fs::remove_dir_all(&dir).ok();
    }
}
