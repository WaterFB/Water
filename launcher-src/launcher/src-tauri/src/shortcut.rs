//! Only explicit UI commands can change the fixed desktop entry. The shortcut
//! targets this launcher, so moving settings or changing them needs no rewrite.
use std::{fs, path::Path};
#[cfg(test)]
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tauri::{AppHandle, Manager, async_runtime};

use crate::{Launcher, Reply, begin_operation, platform::shortcut as platform, reply};
pub(crate) use crate::platform::instance::launcher_path;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Created,
    Updated,
    Removed,
    Absent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entry {
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Launcher,
    QuickPlay,
}

#[tauri::command]
pub async fn create_desktop_shortcut(app: AppHandle) -> Reply<Outcome> {
    change(app, Entry::QuickPlay, false).await
}

#[tauri::command]
pub async fn remove_desktop_shortcut(app: AppHandle) -> Reply<Outcome> {
    change(app, Entry::QuickPlay, true).await
}

/// The shortcut that opens this window, beside the one that starts the game.
#[tauri::command]
pub async fn create_launcher_shortcut(app: AppHandle) -> Reply<Outcome> {
    change(app, Entry::Launcher, false).await
}

#[tauri::command]
pub async fn remove_launcher_shortcut(app: AppHandle) -> Reply<Outcome> {
    change(app, Entry::Launcher, true).await
}

async fn change(app: AppHandle, entry: Entry, remove: bool) -> Reply<Outcome> {
    async_runtime::spawn_blocking(move || {
        let state = app.state::<Launcher>();
        let (_operation, settings) =
            begin_operation(&state, "Another launcher operation is in progress")?;
        drop(settings);
        let desktop = reply(
            app.path()
                .desktop_dir()
                .context("Could not locate the desktop folder"),
        )?;
        let exe = reply(launcher_path(&app).context("Could not locate the launcher"))?;
        reply(match entry {
            Entry::QuickPlay => edit(&desktop, &exe, remove),
            #[cfg(windows)]
            Entry::Launcher => edit_launcher(&desktop, &exe, remove),
            // The page has no row for it there.
            #[cfg(not(windows))]
            Entry::Launcher => Err(anyhow::anyhow!("This shortcut is for Windows.")),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn check(desktop: &Path, exe: &Path) -> Result<()> {
    ensure!(desktop.is_dir(), "The desktop folder does not exist.");
    ensure!(
        exe.is_absolute() && exe.is_file(),
        "Could not locate the launcher."
    );
    Ok(())
}

fn create(path: &Path, desktop: &Path, exe: &Path, entry: Entry) -> Result<Outcome> {
    let temp = tempfile::Builder::new()
        .suffix(platform::NAME)
        .tempfile_in(desktop)
        .context("Creating a temporary desktop shortcut")?
        .into_temp_path();
    platform::write(&temp, exe, entry).context("Writing the desktop shortcut")?;
    temp.persist_noclobber(path)
        .context("Saving the desktop shortcut")?;
    Ok(Outcome::Created)
}

/// It has a name of its own, so it never meets the quick-play entry or the
/// link of an installer. An existing link to this launcher stays as it is.
#[cfg(windows)]
fn edit_launcher(desktop: &Path, exe: &Path, remove: bool) -> Result<Outcome> {
    check(desktop, exe)?;
    let path = desktop.join(platform::LAUNCHER_NAME);
    match inspect(&path, exe)? {
        Some((Entry::Launcher, original)) if remove => {
            remove_checked(&path, exe, original, Entry::Launcher, || {})
        }
        Some((Entry::Launcher, _)) => Ok(Outcome::Updated),
        Some((Entry::QuickPlay, _)) => {
            anyhow::bail!("The desktop shortcut is customized. Rename it first.")
        }
        None if remove => Ok(Outcome::Absent),
        None => create(&path, desktop, exe, Entry::Launcher),
    }
}

fn edit(desktop: &Path, exe: &Path, remove: bool) -> Result<Outcome> {
    check(desktop, exe)?;
    let primary = desktop.join(platform::NAME);
    // Never rebuild an existing launcher link. Even a stock looking .lnk can
    // contain user metadata that IShellLink cannot reproduce.
    let mut path = primary;
    let mut existing = inspect(&path, exe)?;
    if let Some(second) = platform::ALTERNATE
        && (matches!(existing, Some((Entry::Launcher, _)))
            || (existing.is_none() && fs::symlink_metadata(desktop.join(second)).is_ok()))
    {
        path = desktop.join(second);
        existing = inspect(&path, exe)?;
    }
    match existing {
        // A plain shortcut to this launcher (no arguments) is our own entry:
        // report it as present instead of as a customized shortcut.
        Some((Entry::Launcher, _)) if !remove => Ok(Outcome::Updated),
        Some((Entry::Launcher, _)) => {
            anyhow::bail!("The desktop shortcut is customized. Rename it first.")
        }
        Some((Entry::QuickPlay, original)) if remove => {
            remove_checked(&path, exe, original, Entry::QuickPlay, || {})
        }
        // The target, arguments and properties already match. No replacement
        // is necessary and a concurrent desktop change cannot be overwritten.
        Some((Entry::QuickPlay, _)) => Ok(Outcome::Updated),
        None if remove => Ok(Outcome::Absent),
        None => create(&path, desktop, exe, Entry::QuickPlay),
    }
}

fn inspect(path: &Path, exe: &Path) -> Result<Option<(Entry, same_file::Handle)>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("Checking the desktop shortcut"),
        Ok(meta) => {
            if meta.is_file() {
                let original = same_file::Handle::from_path(path)?;
                if let Some(entry) = platform::inspect(path, exe)? {
                    return Ok(Some((entry, original)));
                }
            }
            anyhow::bail!(
                "Another file or a customized shortcut already exists at {}. Rename it first.",
                path.display()
            )
        }
    }
}

fn remove_checked(
    path: &Path,
    exe: &Path,
    original: same_file::Handle,
    entry: Entry,
    before_verify: impl FnOnce(),
) -> Result<Outcome> {
    before_verify();
    platform::remove(path, exe, &original, entry, || {})?;
    Ok(Outcome::Removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let desktop = tempfile::tempdir().unwrap();
        let exe = desktop
            .path()
            .join("Portable Water 日本語")
            .join("water-launcher.exe");
        fs::create_dir(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"fixture").unwrap();
        (desktop, exe)
    }

    #[test]
    fn shortcut_round_trip_is_idempotent_and_scoped_to_this_installation() {
        let (desktop, exe) = fixture();
        let dir = desktop.path();
        let path = dir.join(platform::NAME);
        assert_eq!(edit(dir, &exe, false).unwrap(), Outcome::Created);
        assert!(platform::inspect(&path, &exe).unwrap() == Some(Entry::QuickPlay));
        assert_eq!(edit(dir, &exe, false).unwrap(), Outcome::Updated);
        let other = dir.join("other.exe");
        fs::write(&other, b"other").unwrap();
        assert!(edit(dir, &other, false).is_err());
        assert!(edit(dir, &other, true).is_err());
        assert_eq!(edit(dir, &exe, true).unwrap(), Outcome::Removed);
        assert!(!path.exists());
        assert_eq!(edit(dir, &exe, true).unwrap(), Outcome::Absent);
    }

    #[cfg(windows)]
    #[test]
    fn the_launcher_shortcut_is_apart_from_quick_play() {
        let (desktop, exe) = fixture();
        let dir = desktop.path();
        let path = dir.join(platform::LAUNCHER_NAME);
        assert_eq!(edit_launcher(dir, &exe, true).unwrap(), Outcome::Absent);
        assert_eq!(edit_launcher(dir, &exe, false).unwrap(), Outcome::Created);
        assert!(platform::inspect(&path, &exe).unwrap() == Some(Entry::Launcher));
        assert_eq!(edit_launcher(dir, &exe, false).unwrap(), Outcome::Updated);
        assert_eq!(edit(dir, &exe, false).unwrap(), Outcome::Created);
        let other = dir.join("other.exe");
        fs::write(&other, b"other").unwrap();
        assert!(edit_launcher(dir, &other, true).is_err());
        assert_eq!(edit_launcher(dir, &exe, true).unwrap(), Outcome::Removed);
        assert!(!path.exists());
        assert!(dir.join(platform::NAME).is_file());
        // Somebody's own file under that name is not touched.
        fs::write(&path, b"personal").unwrap();
        for remove in [false, true] {
            assert!(edit_launcher(dir, &exe, remove).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"personal");
        }
    }

    #[cfg(windows)]
    #[test]
    fn existing_launcher_is_preserved_byte_for_byte() {
        let (desktop, exe) = fixture();
        let dir = desktop.path();
        let path = dir.join(platform::NAME);
        for custom in [false, true] {
            platform::write(&path, &exe, Entry::Launcher).unwrap();
            if custom {
                platform::customize(&path).unwrap();
            }
            let original = fs::read(&path).unwrap();
            assert_eq!(edit(dir, &exe, true).unwrap(), Outcome::Absent);
            assert_eq!(edit(dir, &exe, false).unwrap(), Outcome::Created);
            assert_eq!(edit(dir, &exe, false).unwrap(), Outcome::Updated);
            assert_eq!(fs::read(&path).unwrap(), original);
            assert!(dir.join(platform::ALTERNATE.unwrap()).is_file());
            assert_eq!(edit(dir, &exe, true).unwrap(), Outcome::Removed);
            assert_eq!(fs::read(&path).unwrap(), original);
        }
    }

    #[test]
    fn a_replacement_during_removal_survives_even_with_identical_contents() {
        let (desktop, exe) = fixture();
        let path = desktop.path().join(platform::NAME);
        for identical in [true, false] {
            platform::write(&path, &exe, Entry::QuickPlay).unwrap();
            let replacement = desktop.path().join("incoming");
            if identical {
                fs::copy(&path, &replacement).unwrap();
            } else {
                fs::write(&replacement, b"private file").unwrap();
            }
            let expected = same_file::Handle::from_path(&replacement).unwrap();
            let (_, original) = inspect(&path, &exe).unwrap().unwrap();
            let result = remove_checked(&path, &exe, original, Entry::QuickPlay, || {
                fs::rename(&replacement, &path).unwrap()
            });
            assert!(result.is_err());
            assert_eq!(same_file::Handle::from_path(&path).unwrap(), expected);
        }
    }

    #[test]
    fn removal_preserves_attributes_of_a_read_only_replacement_and_its_hard_link() {
        let (desktop, exe) = fixture();
        let path = desktop.path().join(platform::NAME);
        let replacement = desktop.path().join("incoming");
        let alias = desktop.path().join("alias");
        platform::write(&path, &exe, Entry::QuickPlay).unwrap();
        let (_, original) = inspect(&path, &exe).unwrap().unwrap();
        fs::write(&replacement, b"keep").unwrap();
        fs::hard_link(&replacement, &alias).unwrap();
        let initial = fs::metadata(&alias).unwrap().permissions();
        let mut read_only = initial.clone();
        read_only.set_readonly(true);
        let result = remove_checked(&path, &exe, original, Entry::QuickPlay, || {
            fs::rename(&replacement, &path).unwrap();
            fs::set_permissions(&path, read_only).unwrap();
        });
        assert!(result.is_err());
        assert!(same_file::is_same_file(&path, &alias).unwrap());
        for file in [&path, &alias] {
            assert_eq!(fs::read(file).unwrap(), b"keep");
            assert!(fs::metadata(file).unwrap().permissions().readonly());
        }
        fs::set_permissions(alias, initial).unwrap();
    }

    #[test]
    fn replacement_at_final_delete_cannot_be_deleted() {
        let (desktop, exe) = fixture();
        let path = desktop.path().join(platform::NAME);
        let replacement = desktop.path().join("incoming");
        fs::write(&replacement, b"keep").unwrap();
        platform::write(&path, &exe, Entry::QuickPlay).unwrap();
        let (_, original) = inspect(&path, &exe).unwrap().unwrap();
        platform::remove(&path, &exe, &original, Entry::QuickPlay, || {
            let moved = fs::rename(&replacement, &path);
            #[cfg(windows)]
            assert!(moved.is_err());
            #[cfg(target_os = "linux")]
            moved.unwrap();
        })
        .unwrap();
        drop(original);
        #[cfg(windows)]
        assert_eq!(fs::read(replacement).unwrap(), b"keep");
        #[cfg(target_os = "linux")]
        assert_eq!(fs::read(path).unwrap(), b"keep");
    }

    #[test]
    fn refuses_unrelated_files_and_missing_desktops() {
        let (desktop, exe) = fixture();
        let dir = desktop.path();
        let path = dir.join(platform::NAME);
        fs::write(&path, b"personal").unwrap();
        for remove in [false, true] {
            assert!(edit(dir, &exe, remove).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"personal");
        }
        let missing = dir.join("missing");
        assert!(edit(&missing, &exe, false).is_err());
        assert!(!missing.exists());
    }
}
