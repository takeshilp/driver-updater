//! The backup library: sizes for the list, deleting one copy safely, and the start-up sweep of crash leftovers.
//!
//! A copy is deleted by renaming `backup-<id>` to `.deleting-<id>` (the commit point: from then on it is not listed and cannot be
//! restored) and then removing that folder. Nothing outside `<work>/backups/backup-*` is ever deleted by the delete command; the sweep
//! removes only the leftovers named in a snapshot taken before the window exists.

use super::{
    BackupManifest, DriverBackup, backup_root, folder_bytes, history, is_backup_directory,
    list_backups, listed_hash, read_backup_manifest,
};
use serde::Serialize;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows_sys::Win32::System::Threading::CreateMutexW;

/// A listed copy with the space it takes. The size is computed only for the library list: `list_backups` stays cheap for its other callers.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryBackup {
    #[serde(flatten)]
    backup: DriverBackup,
    /// Sum of the file lengths under the copy's folder; `None` when it could not be counted (a reparse point or an I/O error inside).
    size_bytes: Option<u64>,
}

pub fn list_with_sizes(
    work: &Path,
    instance_id: Option<&str>,
) -> Result<Vec<LibraryBackup>, String> {
    Ok(list_backups(work, instance_id)?
        .into_iter()
        .map(|backup| LibraryBackup {
            size_bytes: folder_bytes(Path::new(&backup.directory)).ok(),
            backup,
        })
        .collect())
}

fn needed_refusal(directory: &Path) -> String {
    format!(
        "Копия может понадобиться для отката незавершённого изменения драйвера этого устройства (перезагрузка не подтверждена или установка завершилась с ошибкой). Копия не удалена. Чтобы снять запрет, подключите устройство и перезагрузите компьютер — после перезагрузки приложение подтвердит изменение, — или завершите изменение повторной установкой или восстановлением. Если запрет не снимается, папку копии можно удалить вручную: {}",
        directory.display()
    )
}

fn unreadable_journal_refusal(directory: &Path) -> String {
    format!(
        "В журнале операций этого устройства есть запись, которую эта версия приложения не может прочитать. Копия не удалена. Если копия точно не нужна, папку можно удалить вручную: {}",
        directory.display()
    )
}

fn version_needed(version: &str, needed: &[String]) -> bool {
    needed
        .iter()
        .any(|item| history::same_version(version, item))
}

/// Deletes one listed copy. Returns `Ok(true)` when the folder is gone and `Ok(false)` when the copy is already unlisted and unusable
/// but some of its files are held by another program (the start-up sweep removes them later).
pub fn delete_backup(
    work: &Path,
    directory: &Path,
    expected_sha256: Option<&str>,
    instance_id: &str,
    newest: bool,
) -> Result<bool, String> {
    let snapshot = crate::inventory::scan()?;
    // The reconciled read can take tens of seconds; the strict re-read inside `delete_checked` closes the window it leaves.
    let needed = history::rollback_needed(work, instance_id, &snapshot)
        .map_err(|_| "Не удалось прочитать журнал операций устройства. Копия не удалена.")?;
    delete_checked(
        work,
        directory,
        expected_sha256,
        instance_id,
        newest,
        history::present_version(&snapshot, instance_id),
        &needed,
    )
}

fn delete_checked(
    work: &Path,
    directory: &Path,
    expected_sha256: Option<&str>,
    instance_id: &str,
    newest: bool,
    current_version: Option<&str>,
    needed: &[String],
) -> Result<bool, String> {
    let root = backup_root(work)?.ok_or("Хранилище резервных копий не найдено.")?;
    if directory.parent() != Some(root.as_path()) || !is_backup_directory(directory) {
        return Err("Выбрана папка вне хранилища резервных копий.".into());
    }
    // A junction or symlink named `backup-x` is refused here (checked_metadata).
    let (manifest, _) = read_backup_manifest(directory)?;
    if !manifest.instance_id.eq_ignore_ascii_case(instance_id)
        || !same_listed_hash(&manifest, directory, expected_sha256)
    {
        return Err("Копия изменилась после чтения списка. Обновите список.".into());
    }
    let is_newest = list_backups(work, Some(instance_id))?
        .first()
        .is_some_and(|backup| Path::new(&backup.directory) == directory);
    if is_newest && !newest {
        return Err("Список копий изменился. Обновите список и повторите удаление.".into());
    }
    if version_needed(&manifest.driver_version, needed) {
        return Err(needed_refusal(directory));
    }
    let now = history::needed_versions_now(work, instance_id, current_version)
        .map_err(|_| unreadable_journal_refusal(directory))?;
    if version_needed(&manifest.driver_version, &now) {
        return Err(needed_refusal(directory));
    }

    // The new name comes from the validated folder name, never from the manifest.
    let id = directory
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("backup-"))
        .ok_or("Выбрана папка вне хранилища резервных копий.")?;
    let doomed = root.join(format!(".deleting-{id}"));
    if std::fs::symlink_metadata(&doomed).is_ok() {
        return Err("Копия используется другой программой или недоступна (папка удаления уже существует). Копия не удалена.".into());
    }
    // Commit point: a copy is either still whole and listed, or unlisted for good.
    std::fs::rename(directory, &doomed).map_err(|error| {
        format!("Копия используется другой программой или недоступна ({error}). Копия не удалена.")
    })?;
    // remove_dir_all does not follow junctions or symlinks, at the root or inside, and removes hard links as names.
    Ok(std::fs::remove_dir_all(&doomed).is_ok())
}

fn same_listed_hash(
    manifest: &BackupManifest,
    directory: &Path,
    expected_sha256: Option<&str>,
) -> bool {
    match (listed_hash(manifest, directory), expected_sha256) {
        (None, None) => true,
        (Some(listed), Some(expected)) => listed.eq_ignore_ascii_case(expected),
        _ => false,
    }
}
// shortcut: the checks and the rename are not atomic against someone who can write `.data\backups` swapping a folder for a junction in
// between; remove_dir_all never follows links and the GUI normally runs unelevated; add a handle-based check (FILE_FLAG_OPEN_REPARSE_POINT
// + GetFinalPathNameByHandleW) if deletes ever run elevated by design.
// shortcut: an unreadable copy (broken manifest) is not listed and so cannot be deleted from the app; add a delete for unlisted
// `backup-*` folders if users keep such copies.

/// Holds the instance mutex for the life of the process. `sole` is true when no other Driver Updater window (of this build or a newer one)
/// had it. A failure or `ACCESS_DENIED` (an elevated window owns it) counts as not sole, so nothing is swept.
pub fn claim_instance() -> (Option<OwnedHandle>, bool) {
    claim_named("Global\\DriverUpdater.Instance")
}

fn claim_named(name: &str) -> (Option<OwnedHandle>, bool) {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated; null attributes give the default security; GetLastError follows the call on the same thread.
    let (handle, last_error) = unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
        (handle, GetLastError())
    };
    if handle.is_null() {
        return (None, false);
    }
    // SAFETY: the handle is valid and owned by nobody else.
    let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
    (Some(owned), last_error != ERROR_ALREADY_EXISTS)
}

fn plain_directory(path: &Path) -> bool {
    matches!(crate::packages::checked_metadata(path), Ok(Some(entry)) if entry.is_dir())
}

/// The crash leftovers to remove, by name: `backups/.pending-*` (a copy cut short), `backups/.deleting-*` (a delete cut short),
/// `packages/inspect-*` (a package inspection cut short). Nothing when another window may be running: its live scratch looks the same.
/// Call it before the window exists, so this process has no scratch of its own yet.
// shortcut: windows of versions before 1.4.0 hold no instance mutex, so the first 1.4.0 start next to such an open window (for example
// during a self-update hand-over) can remove that window's live `inspect-*` or `.pending-*`; it then fails closed (the inspected package
// is refused or the copy errors, no driver is touched); drop this once no pre-1.4.0 build is supported.
// shortcut: one global mutex name, so a window with another DRIVERUPDATER_RUST_WORKDIR also counts as another instance; key the name by
// the work folder if that matters. Leftovers stay until a later sole start; sweep on library refresh if users report lost space.
pub fn leftovers(work: &Path, sole: bool) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if !sole {
        return found;
    }
    for (folder, prefixes) in [
        ("backups", &[".pending-", ".deleting-"][..]),
        ("packages", &["inspect-"][..]),
    ] {
        let root = work.join(folder);
        // A missing, non-folder or reparse-point root yields nothing and is never created.
        let Some(entries) = plain_directory(&root)
            .then(|| std::fs::read_dir(&root).ok())
            .flatten()
        else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let named = entry
                .file_name()
                .to_str()
                .is_some_and(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)));
            if named && plain_directory(&path) {
                found.push(path);
            }
        }
    }
    found
}

/// Removes the snapshot from `leftovers`; a path that is no longer a plain folder is skipped, errors are ignored (retried at a later sole start).
pub fn remove_leftovers(paths: Vec<PathBuf>) {
    for path in paths {
        if plain_directory(&path) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::process::Command;

    const DEVICE: &str = r"ROOT\LIBRARYTEST\0000";

    /// A schema-2 copy: manifest, matching hash, one payload file. Returns its folder.
    fn make_backup(work: &Path, id: &str, version: &str, created: &str) -> PathBuf {
        let directory = work.join("backups").join(format!("backup-{id}"));
        std::fs::create_dir_all(directory.join("package")).unwrap();
        let manifest = serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 2, "createdAt": created, "instanceId": DEVICE,
            "classGuid": "{4D36E97D-E325-11CE-BFC1-08002BE10318}", "hardwareIds": ["ROOT\\LIBRARYTEST"],
            "publishedInf": "oem9.inf", "driverVersion": version, "driverProvider": null,
            "inf": "a.inf", "catalog": "a.cat", "files": [], "inbox": null,
        }))
        .unwrap();
        std::fs::write(directory.join("manifest.json"), &manifest).unwrap();
        std::fs::write(
            directory.join("manifest.sha256"),
            hex::encode_upper(Sha256::digest(&manifest)),
        )
        .unwrap();
        std::fs::write(directory.join("package").join("a.sys"), [7u8; 100]).unwrap();
        directory
    }

    fn listed_hash_of(directory: &Path) -> Option<String> {
        list_backups(directory.parent().unwrap().parent().unwrap(), None)
            .unwrap()
            .into_iter()
            .find(|backup| Path::new(&backup.directory) == directory)
            .and_then(|backup| backup.sha256)
    }

    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap()
    }

    fn junction(link: &Path, target: &Path) {
        let output = Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(output.status.success(), "mklink failed: {output:?}");
    }

    /// Every file and folder under `root` with its length: equal before and after means nothing changed.
    fn tree(root: &Path) -> BTreeMap<PathBuf, u64> {
        fn walk(path: &Path, map: &mut BTreeMap<PathBuf, u64>) {
            let metadata = std::fs::symlink_metadata(path).unwrap();
            map.insert(path.to_path_buf(), metadata.len());
            // A junction is recorded but never followed.
            if metadata.is_dir() && crate::packages::checked_metadata(path).is_ok() {
                for entry in std::fs::read_dir(path).unwrap() {
                    walk(&entry.unwrap().path(), map);
                }
            }
        }
        let mut map = BTreeMap::new();
        walk(root, &mut map);
        map
    }

    fn delete(
        work: &Path,
        directory: &Path,
        newest: bool,
        needed: &[&str],
    ) -> Result<bool, String> {
        let hash = listed_hash_of(directory);
        let needed: Vec<String> = needed.iter().map(|item| item.to_string()).collect();
        delete_checked(
            work,
            directory,
            hash.as_deref(),
            DEVICE,
            newest,
            Some("2.0.0.0"),
            &needed,
        )
    }

    #[test]
    fn library_lists_sizes() {
        let work = tempfile::tempdir().unwrap();
        let directory = make_backup(work.path(), "A1", "1.0.0.0", "2026-01-01T00:00:00Z");
        let expected: u64 = ["manifest.json", "manifest.sha256", "package/a.sys"]
            .iter()
            .map(|name| std::fs::metadata(directory.join(name)).unwrap().len())
            .sum();
        let started = std::time::Instant::now();
        let listed = list_with_sizes(work.path(), None).unwrap();
        println!("list_with_sizes took {:?}", started.elapsed());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].size_bytes, Some(expected));
        let json = serde_json::to_value(&listed).unwrap();
        assert_eq!(json[0]["sizeBytes"], expected);
        assert_eq!(json[0]["driverVersion"], "1.0.0.0");
        assert!(json[0]["directory"].is_string());

        // A junction inside a copy makes the size unknown, the copy is still listed.
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("big.bin"), [0u8; 1000]).unwrap();
        junction(&directory.join("package").join("link"), outside.path());
        let listed = list_with_sizes(work.path(), None).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].size_bytes, None);
        assert_eq!(
            std::fs::read(outside.path().join("big.bin")).unwrap().len(),
            1000
        );
        std::fs::remove_dir(directory.join("package").join("link")).unwrap();

        // No backups folder: an empty list.
        let empty = tempfile::tempdir().unwrap();
        assert!(list_with_sizes(empty.path(), None).unwrap().is_empty());
    }

    #[test]
    fn delete_refuses_paths_outside_the_store() {
        let work = tempfile::tempdir().unwrap();
        let good = make_backup(work.path(), "A1", "1.0.0.0", "2026-01-01T00:00:00Z");
        let other = tempfile::tempdir().unwrap();
        let outside = make_backup(other.path(), "B2", "1.0.0.0", "2026-01-01T00:00:00Z");
        let backups = work.path().join("backups");
        std::fs::create_dir(backups.join(".pending-x")).unwrap();
        std::fs::write(backups.join(".pending-x").join("file"), b"half").unwrap();
        make_backup(work.path(), "C-3", "1.0.0.0", "2026-01-01T00:00:00Z");
        let victim = tempfile::tempdir().unwrap();
        std::fs::write(victim.path().join("keep.txt"), b"keep").unwrap();
        junction(&backups.join("backup-J"), victim.path());
        // A copy whose `.deleting-` name is already taken.
        let busy = make_backup(work.path(), "K4", "1.0.0.0", "2026-01-02T00:00:00Z");
        std::fs::create_dir(backups.join(".deleting-K4")).unwrap();
        std::fs::write(backups.join(".deleting-K4").join("old"), b"old").unwrap();
        let before = (tree(work.path()), tree(other.path()), tree(victim.path()));

        let root = canonical(&backups);
        let attempts = [
            outside.clone(),
            backups.join(".pending-x"),
            root.join(".pending-x"),
            root.join("backup-C-3"),
            root.join("backup-J"),
            root.join("backup-A1").join("package"),
            root.join("backup-A1").join("..").join("backup-A1"),
            root.join("backup-missing"),
            root.clone(),
            work.path().to_path_buf(),
        ];
        for attempt in attempts {
            let result = delete_checked(work.path(), &attempt, None, DEVICE, true, None, &[]);
            assert!(result.is_err(), "{} was accepted", attempt.display());
        }
        // A taken `.deleting-` name refuses without changing anything.
        assert!(delete(work.path(), &canonical(&busy), true, &[]).is_err());
        assert_eq!(
            before,
            (tree(work.path()), tree(other.path()), tree(victim.path()))
        );
        assert!(good.exists());

        // `backups` itself a junction: refused, the target is intact.
        let linked = tempfile::tempdir().unwrap();
        let real = tempfile::tempdir().unwrap();
        make_backup(real.path(), "D5", "1.0.0.0", "2026-01-01T00:00:00Z");
        junction(&linked.path().join("backups"), &real.path().join("backups"));
        let target = linked.path().join("backups").join("backup-D5");
        let snapshot = tree(real.path());
        assert!(delete_checked(linked.path(), &target, None, DEVICE, true, None, &[]).is_err());
        assert_eq!(snapshot, tree(real.path()));
    }

    #[test]
    fn delete_binds_to_the_listed_copy() {
        let work = tempfile::tempdir().unwrap();
        let directory = canonical(&make_backup(
            work.path(),
            "A1",
            "1.0.0.0",
            "2026-01-01T00:00:00Z",
        ));
        let hash = listed_hash_of(&directory);
        assert!(hash.is_some());
        let before = tree(work.path());
        let attempt = |expected: Option<&str>, instance: &str| {
            delete_checked(work.path(), &directory, expected, instance, true, None, &[])
        };
        assert!(attempt(Some(&"0".repeat(64)), DEVICE).is_err());
        assert!(attempt(None, DEVICE).is_err());
        assert!(attempt(hash.as_deref(), r"ROOT\ANOTHER\0000").is_err());
        assert_eq!(before, tree(work.path()));
        // The hash is compared without regard to case, the device id too.
        let lower = hash.as_deref().map(str::to_ascii_lowercase);
        assert_eq!(
            attempt(lower.as_deref(), &DEVICE.to_ascii_lowercase()),
            Ok(true)
        );
        assert!(!directory.exists());
    }

    #[test]
    fn delete_needs_the_newest_acknowledged() {
        let work = tempfile::tempdir().unwrap();
        let older = canonical(&make_backup(
            work.path(),
            "A1",
            "1.0.0.0",
            "2026-01-01T00:00:00Z",
        ));
        let newer = canonical(&make_backup(
            work.path(),
            "B2",
            "2.0.0.0",
            "2026-02-01T00:00:00Z",
        ));
        let before = tree(work.path());
        assert!(delete(work.path(), &newer, false, &[]).is_err());
        assert_eq!(before, tree(work.path()));
        assert_eq!(delete(work.path(), &older, false, &[]), Ok(true));
        assert!(!older.exists());
        // Now the only copy: it is the newest.
        assert!(delete(work.path(), &newer, false, &[]).is_err());
        assert_eq!(delete(work.path(), &newer, true, &[]), Ok(true));
        assert!(!newer.exists());
        let leftover: Vec<_> = std::fs::read_dir(work.path().join("backups"))
            .unwrap()
            .collect();
        assert!(leftover.is_empty());
        // `newest = true` on a copy that is not the newest is accepted: the UI only over-warns.
        let first = canonical(&make_backup(
            work.path(),
            "C3",
            "1.0.0.0",
            "2026-01-01T00:00:00Z",
        ));
        make_backup(work.path(), "D4", "2.0.0.0", "2026-02-01T00:00:00Z");
        assert_eq!(delete(work.path(), &first, true, &[]), Ok(true));
    }

    #[test]
    fn delete_keeps_a_copy_the_journal_needs() {
        let work = tempfile::tempdir().unwrap();
        let old = canonical(&make_backup(
            work.path(),
            "A1",
            "1.0.0.0",
            "2026-01-01T00:00:00Z",
        ));
        let spelled = canonical(&make_backup(
            work.path(),
            "B2",
            "1.00.0.0",
            "2026-01-02T00:00:00Z",
        ));
        let other = canonical(&make_backup(
            work.path(),
            "C3",
            "3.0.0.0",
            "2026-01-03T00:00:00Z",
        ));
        let before = tree(work.path());
        let error = delete(work.path(), &old, false, &["1.0.0.0"]).unwrap_err();
        assert!(error.contains("Копия не удалена"));
        assert!(error.contains(&old.display().to_string()));
        assert!(delete(work.path(), &spelled, false, &["1.0.0.0"]).is_err());
        assert_eq!(before, tree(work.path()));
        // The journal asks for another version only.
        assert_eq!(delete(work.path(), &other, true, &["1.0.0.0"]), Ok(true));
    }

    #[test]
    fn delete_never_leaves_a_listed_half_copy() {
        use std::os::windows::fs::OpenOptionsExt;
        let work = tempfile::tempdir().unwrap();
        let directory = canonical(&make_backup(
            work.path(),
            "A1",
            "1.0.0.0",
            "2026-01-01T00:00:00Z",
        ));
        let held_path = directory.join("package").join("a.sys");
        // Shared for read and write but not for delete, like a program that scans the file.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&held_path)
            .unwrap();
        let result = delete(work.path(), &directory, true, &[]);
        let doomed = work.path().join("backups").join(".deleting-A1");
        match &result {
            Err(message) => {
                println!("a held file made the rename fail: {message}");
                assert!(message.contains("Копия не удалена"));
                // Nothing changed: still whole and still listed.
                assert!(directory.join("manifest.json").exists());
                assert!(held_path.exists());
                assert!(!doomed.exists());
                assert_eq!(list_backups(work.path(), None).unwrap().len(), 1);
            }
            Ok(complete) => {
                println!("a held file: rename worked, complete = {complete}");
                assert!(!directory.exists());
                assert!(list_backups(work.path(), None).unwrap().is_empty());
                if !complete {
                    assert!(doomed.exists());
                }
            }
        }
        drop(held);
        if result.is_err() {
            // Released: the same delete now works.
            assert_eq!(delete(work.path(), &directory, true, &[]), Ok(true));
        } else if doomed.exists() {
            // The sweep at the next sole start removes what a program held.
            let found = leftovers(work.path(), true);
            assert_eq!(found, vec![doomed.clone()]);
            remove_leftovers(found);
            assert!(!doomed.exists());
        }
    }

    #[test]
    fn delete_does_not_follow_junctions_inside() {
        let work = tempfile::tempdir().unwrap();
        let directory = canonical(&make_backup(
            work.path(),
            "A1",
            "1.0.0.0",
            "2026-01-01T00:00:00Z",
        ));
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("sub")).unwrap();
        std::fs::write(outside.path().join("sub").join("keep.txt"), b"keep").unwrap();
        std::fs::write(outside.path().join("keep2.txt"), b"keep too").unwrap();
        junction(&directory.join("package").join("link"), outside.path());
        let before = tree(outside.path());
        // The junction makes the folder unreadable to the size count, not to the delete.
        assert_eq!(delete(work.path(), &directory, true, &[]), Ok(true));
        assert!(!directory.exists());
        assert!(!work.path().join("backups").join(".deleting-A1").exists());
        assert_eq!(before, tree(outside.path()));
    }

    #[test]
    fn sweep_removes_only_snapshot_leftovers() {
        let work = tempfile::tempdir().unwrap();
        let backups = work.path().join("backups");
        let packages = work.path().join("packages");
        for folder in [
            backups.join(".pending-a"),
            backups.join(".deleting-b"),
            backups.join("backup-keep"),
            packages.join("inspect-c").join("cab-inside"),
            packages.join("downloads-v2").join("x"),
            packages.join("cab-z"),
        ] {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("file"), b"data").unwrap();
        }
        std::fs::write(backups.join(".pending-file"), b"not a folder").unwrap();
        let victim = tempfile::tempdir().unwrap();
        std::fs::write(victim.path().join("keep.txt"), b"keep").unwrap();
        junction(&backups.join(".pending-j"), victim.path());
        let before = (tree(work.path()), tree(victim.path()));

        assert!(leftovers(work.path(), false).is_empty());
        assert_eq!(before, (tree(work.path()), tree(victim.path())));

        let mut found = leftovers(work.path(), true);
        found.sort();
        assert_eq!(
            found,
            vec![
                backups.join(".deleting-b"),
                backups.join(".pending-a"),
                packages.join("inspect-c"),
            ]
        );
        // A scratch folder created after the snapshot survives the removal.
        std::fs::create_dir(backups.join(".pending-new")).unwrap();
        remove_leftovers(found);
        assert!(!backups.join(".pending-a").exists());
        assert!(!backups.join(".deleting-b").exists());
        assert!(!packages.join("inspect-c").exists());
        for kept in [
            backups.join(".pending-new"),
            backups.join(".pending-file"),
            backups.join(".pending-j"),
            backups.join("backup-keep"),
            packages.join("downloads-v2").join("x"),
            packages.join("cab-z"),
        ] {
            assert!(kept.exists(), "{} was removed", kept.display());
        }
        assert_eq!(
            std::fs::read(victim.path().join("keep.txt")).unwrap(),
            b"keep"
        );

        // A leftover that became a junction between the snapshot and the removal is skipped.
        let late = backups.join(".pending-late");
        std::fs::create_dir(&late).unwrap();
        let snapshot = leftovers(work.path(), true);
        assert!(snapshot.contains(&late));
        std::fs::remove_dir(&late).unwrap();
        junction(&late, victim.path());
        remove_leftovers(snapshot);
        assert_eq!(
            std::fs::read(victim.path().join("keep.txt")).unwrap(),
            b"keep"
        );

        // `backups` and `packages` that are junctions give no candidates, and nothing is deleted or created.
        let linked = tempfile::tempdir().unwrap();
        let real = tempfile::tempdir().unwrap();
        for name in ["backups", "packages"] {
            let target = real.path().join(name);
            std::fs::create_dir(&target).unwrap();
            std::fs::create_dir(target.join(".pending-x")).unwrap();
            std::fs::create_dir(target.join("inspect-x")).unwrap();
            junction(&linked.path().join(name), &target);
        }
        let snapshot = tree(real.path());
        assert!(leftovers(linked.path(), true).is_empty());
        assert_eq!(snapshot, tree(real.path()));
        // Missing folders are fine and are not created.
        let empty = tempfile::tempdir().unwrap();
        assert!(leftovers(empty.path(), true).is_empty());
        assert!(!empty.path().join("backups").exists());
        assert!(!empty.path().join("packages").exists());
    }

    #[test]
    fn instance_claim_detects_a_second_holder() {
        let name = format!("Global\\DriverUpdater.InstanceTest.{}", std::process::id());
        let (first, sole) = claim_named(&name);
        assert!(first.is_some() && sole);
        let (second, sole) = claim_named(&name);
        assert!(second.is_some() && !sole);
        drop((first, second));
        let (third, sole) = claim_named(&name);
        assert!(third.is_some() && sole);
    }

    #[test]
    fn delete_refuses_a_change_recorded_in_the_journal() {
        use super::super::history::DriverChange;
        use crate::inventory::Device;
        let work = tempfile::tempdir().unwrap();
        let old = canonical(&make_backup(
            work.path(),
            "A1",
            "1.0.0.0",
            "2026-01-01T00:00:00Z",
        ));
        let newer = canonical(&make_backup(
            work.path(),
            "B2",
            "2.0.0.0",
            "2026-02-01T00:00:00Z",
        ));
        let record: DriverChange = serde_json::from_value(serde_json::json!({
            "action": "update", "outcome": "restart_required",
            "previousVersion": "1.0.0.0", "selectedVersion": "2.0.0.0",
            "time": "2026-01-15T00:00:00Z",
        }))
        .unwrap();
        let saved = history::save_test_record(work.path(), DEVICE, &record);
        let mut snapshot = crate::empty_inventory();
        snapshot.devices.push(Device {
            instance_id: DEVICE.into(),
            name: "Library test".into(),
            class_name: "System".into(),
            class_guid: "{4D36E97D-E325-11CE-BFC1-08002BE10318}".into(),
            manufacturer: None,
            driver_provider: None,
            driver_version: Some("2.0.0.0".into()),
            driver_date: None,
            driver_inf_path: Some("oem9.inf".into()),
            hardware_ids: vec![],
            compatible_ids: vec![],
            is_present: true,
            problem_code: Some(0),
            parent_instance_id: None,
            service: None,
            matching_device_id: None,
        });
        let before = tree(work.path());
        let needed = history::rollback_needed(work.path(), DEVICE, &snapshot).unwrap();
        assert_eq!(needed, ["1.0.0.0"]);
        let refused = delete_checked(
            work.path(),
            &old,
            listed_hash_of(&old).as_deref(),
            DEVICE,
            false,
            history::present_version(&snapshot, DEVICE),
            &needed,
        );
        assert!(refused.unwrap_err().contains("Копия не удалена"));
        assert_eq!(before, tree(work.path()));

        // The slow read saw nothing, yet a record is on disk by the time of the strict re-read.
        let stale = delete_checked(
            work.path(),
            &old,
            listed_hash_of(&old).as_deref(),
            DEVICE,
            false,
            Some("2.0.0.0"),
            &[],
        );
        assert!(stale.unwrap_err().contains("Копия не удалена"));
        assert_eq!(before, tree(work.path()));
        // The newer copy is not what the record needs.
        assert_eq!(
            delete_checked(
                work.path(),
                &newer,
                listed_hash_of(&newer).as_deref(),
                DEVICE,
                true,
                Some("2.0.0.0"),
                &needed,
            ),
            Ok(true)
        );
        // A record of a newer build the strict read cannot parse refuses everything.
        std::fs::write(
            saved
                .parent()
                .unwrap()
                .join(format!("event-{}.json", "b".repeat(32))),
            br#"{"outcome":"from_the_future"}"#,
        )
        .unwrap();
        let unreadable = delete_checked(
            work.path(),
            &old,
            listed_hash_of(&old).as_deref(),
            DEVICE,
            true,
            Some("2.0.0.0"),
            &[],
        );
        assert!(unreadable.unwrap_err().contains("не может прочитать"));
    }
}
