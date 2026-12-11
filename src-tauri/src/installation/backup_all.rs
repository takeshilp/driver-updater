//! "Save all drivers": one ordinary backup per present device that runs on a third-party (`oemN.inf`) driver.
//! Every copy comes from the unchanged `backup_current` path, so it is restorable for its own device; this module only plans the
//! batch, skips devices that already have a confirmed copy, refuses what cannot fit and reports each device.
//!
//! shortcut: one copy per device, so a package that serves N devices is copied N times (5 packages, ~3 MB on the dev machine); a
//! multi-device manifest would save that for large packages on many devices, upgrade only if it is measured to matter.
//! shortcut: packages over MAX_DIRECT_PAYLOAD (GPU drivers, 2.9 GB for NVIDIA here) are refused as `too_large`; raising the limit must
//! also raise the inspection of copies, verify and the elevated restore, so it is a separate roadmap item.
//! shortcut: an existing copy counts as saved when its manifest hash and its INF and CAT hashes match the driver store; its payload is
//! re-checked only by verify_backup before a restore.
//! shortcut: a killed process (power loss, Task Manager) can leave one `.pending-*` in backups/ and one `inspect-*` in packages/;
//! list_backups ignores both, 1.4.0 item 2 should sweep them (window close and self-update restart are blocked by ChangeGuard).

use super::{
    DriverBackup, backup_current_cancellable, backup_hashes, backup_preflight, list_backups,
    oem_source, read_backup_manifest, rollback_state, stored_backup_hash,
};
use crate::inventory::Device;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The largest INF or CAT that is hashed to confirm an existing copy.
const MAX_STORE_FILE: u64 = 64 * 1024 * 1024;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupAllItem {
    instance_id: String,
    device_name: String,
    published_inf: String,
    driver_version: String,
    provider: Option<String>,
    /// "saved" | "already_saved" | "too_large" | "no_space" | "failed"
    outcome: &'static str,
    detail: Option<String>,
    directory: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupAllReport {
    items: Vec<BackupAllItem>,
    total: usize,
    cancelled: bool,
    skipped_inbox: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupAllProgress {
    done: usize,
    total: usize,
    current: String,
}

/// Present devices on a driver-store `oemN.inf` driver with a version, ordered by instance id, and the number of devices on a
/// Windows inbox driver (not copied: Windows itself holds those).
fn plan(devices: &[Device]) -> (Vec<&Device>, usize) {
    let mut chosen = Vec::new();
    let mut skipped_inbox = 0;
    for device in devices.iter().filter(|device| device.is_present) {
        let Some(inf) = device.driver_inf_path.as_deref() else {
            continue;
        };
        match rollback_state(Some(inf), |_| true) {
            "inbox_package" => skipped_inbox += 1,
            "source_available" if device.driver_version.is_some() => chosen.push(device),
            _ => {}
        }
    }
    chosen.sort_by(|left, right| left.instance_id.cmp(&right.instance_id));
    (chosen, skipped_inbox)
}

/// The newest library entry that could already be this device's copy of its current package: an OEM copy with a stored hash for the
/// same instance, published name and version. `library` is newest first (list_backups order).
fn existing_candidate<'a>(
    device: &Device,
    inf: &str,
    version: &str,
    library: &'a [DriverBackup],
) -> Option<&'a DriverBackup> {
    library.iter().find(|backup| {
        backup.sha256.is_some()
            && !backup.inbox
            && backup.instance_id.eq_ignore_ascii_case(&device.instance_id)
            && backup.published_inf.eq_ignore_ascii_case(inf)
            && backup.driver_version == version
    })
}

/// True when the copy in `directory` is intact at the manifest level and was made from the package that is in the driver store now:
/// the manifest matches its stored hash, and the store's INF and CAT hash like the manifest's entries (the CAT signs every payload
/// file). Any error or mismatch is `false`, so a new copy is made; the old one is never touched.
fn confirmed(directory: &Path, store_inf: &Path) -> bool {
    confirm(directory, store_inf).unwrap_or(false)
}

fn confirm(directory: &Path, store_inf: &Path) -> Result<bool, String> {
    let (manifest, raw) = read_backup_manifest(directory)?;
    let stored = stored_backup_hash(directory)?;
    if manifest.schema_version != 2
        || manifest.inbox.is_some()
        || !hex::encode_upper(Sha256::digest(&raw)).eq_ignore_ascii_case(&stored)
    {
        return Ok(false);
    }
    let folder = store_inf
        .parent()
        .ok_or("Не удалось определить папку драйвера.")?;
    if !store_inf
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(&manifest.inf))
    {
        return Ok(false);
    }
    let hashes = backup_hashes(&manifest.files)?;
    for name in [&manifest.inf, &manifest.catalog] {
        let Some(expected) = hashes.get(&name.to_ascii_lowercase()) else {
            return Ok(false);
        };
        let path = folder.join(crate::packages::checked_relative(name)?);
        let regular = crate::packages::checked_metadata(&path)?
            .is_some_and(|entry| entry.is_file() && entry.len() <= MAX_STORE_FILE);
        if !regular
            || !crate::packages::digest_file(&path, &AtomicBool::new(false))?
                .eq_ignore_ascii_case(expected)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn item(
    device: &Device,
    inf: &str,
    version: &str,
    outcome: &'static str,
    detail: Option<String>,
    directory: Option<String>,
) -> BackupAllItem {
    BackupAllItem {
        instance_id: device.instance_id.clone(),
        device_name: device.name.clone(),
        published_inf: inf.to_owned(),
        driver_version: version.to_owned(),
        provider: device.driver_provider.clone(),
        outcome,
        detail,
        directory,
    }
}

/// `None` means the batch was cancelled while this device was being copied; nothing was written for it.
fn process(
    work: &Path,
    device: &Device,
    inf: &str,
    version: &str,
    library: &[DriverBackup],
    cancel: &AtomicBool,
) -> Option<BackupAllItem> {
    let Some(source) = oem_source(inf) else {
        return Some(item(
            device,
            inf,
            version,
            "failed",
            Some("Исходный пакет недоступен в хранилище Windows.".into()),
            None,
        ));
    };
    if let Some(existing) = existing_candidate(device, inf, version, library)
        && confirmed(Path::new(&existing.directory), &source)
    {
        return Some(item(
            device,
            inf,
            version,
            "already_saved",
            None,
            Some(existing.directory.clone()),
        ));
    }
    if let Some(folder) = source.parent()
        && let Err((code, message)) = backup_preflight(work, folder)
    {
        return Some(item(device, inf, version, code, Some(message), None));
    }
    match backup_current_cancellable(work, &device.instance_id, inf, version, cancel) {
        Ok(backup) => Some(item(
            device,
            inf,
            version,
            "saved",
            None,
            Some(backup.directory),
        )),
        Err(_) if cancel.load(Ordering::Acquire) => None,
        Err(error) => Some(item(device, inf, version, "failed", Some(error), None)),
    }
}

pub fn run(
    work: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(BackupAllProgress),
) -> Result<BackupAllReport, String> {
    let snapshot = crate::inventory::scan()?;
    // An unreadable library fails the whole action: without it "already saved" cannot be told from "not saved".
    let library = list_backups(work, None)?;
    let (devices, skipped_inbox) = plan(&snapshot.devices);
    let total = devices.len();
    let mut items = Vec::new();
    let mut cancelled = false;
    for (done, device) in devices.into_iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            break;
        }
        progress(BackupAllProgress {
            done,
            total,
            current: device.name.clone(),
        });
        // plan() keeps only devices with both values.
        let (Some(inf), Some(version)) = (
            device.driver_inf_path.as_deref(),
            device.driver_version.as_deref(),
        ) else {
            continue;
        };
        match process(work, device, inf, version, &library, cancel) {
            Some(done_item) => items.push(done_item),
            None => {
                cancelled = true;
                break;
            }
        }
    }
    Ok(BackupAllReport {
        items,
        total,
        cancelled,
        skipped_inbox,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn device(instance_id: &str, inf: Option<&str>, present: bool) -> Device {
        Device {
            instance_id: instance_id.into(),
            name: format!("Device {instance_id}"),
            class_name: "System".into(),
            class_guid: "{4D36E97D-E325-11CE-BFC1-08002BE10318}".into(),
            manufacturer: None,
            driver_provider: Some("Vendor".into()),
            driver_version: inf.map(|_| "1.2.3.4".into()),
            driver_date: None,
            driver_inf_path: inf.map(str::to_owned),
            hardware_ids: vec!["PCI\\VEN_1&DEV_2".into()],
            compatible_ids: Vec::new(),
            is_present: present,
            problem_code: Some(0),
            parent_instance_id: None,
            service: None,
        }
    }

    #[test]
    fn backup_all_plan_skips_inbox_and_absent_devices() {
        let devices = vec![
            device("Z", Some("oem5.inf"), true),
            device("A", Some("OEM12.INF"), true),
            device("M", Some("oem7.inf"), false),
            device("U", Some("usb.inf"), true),
            device("N", None, true),
            device("B", Some("oemx.inf"), true),
        ];
        let (chosen, skipped_inbox) = plan(&devices);
        let ids: Vec<_> = chosen
            .iter()
            .map(|device| device.instance_id.as_str())
            .collect();
        assert_eq!(ids, ["A", "Z"]);
        // `usb.inf` and the malformed `oemx.inf` are both "not a driver-store package".
        assert_eq!(skipped_inbox, 2);
    }

    fn backup(instance: &str, inf: &str, version: &str, sha: bool, inbox: bool) -> DriverBackup {
        DriverBackup {
            instance_id: instance.into(),
            directory: format!("backup-{instance}-{inf}-{version}-{sha}-{inbox}"),
            published_inf: inf.into(),
            driver_version: version.into(),
            sha256: sha.then(|| "AA".into()),
            file_count: 1,
            inbox,
            created_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn backup_all_existing_candidate_needs_exact_binding() {
        let target = device("ROOT\\A", Some("oem5.inf"), true);
        let rejected = vec![
            backup("ROOT\\B", "oem5.inf", "1.2.3.4", true, false),
            backup("ROOT\\A", "oem5.inf", "1.2.3.4", true, true),
            backup("ROOT\\A", "oem5.inf", "1.2.3.4", false, false),
            backup("ROOT\\A", "oem5.inf", "1.2.3.5", true, false),
            backup("ROOT\\A", "oem6.inf", "1.2.3.4", true, false),
        ];
        assert!(existing_candidate(&target, "oem5.inf", "1.2.3.4", &rejected).is_none());
        let mut library = rejected;
        library.push(backup("root\\a", "OEM5.INF", "1.2.3.4", true, false));
        library.push(backup("ROOT\\A", "oem5.inf", "1.2.3.4", true, false));
        // Newest first: the first exact match wins, and the instance id and INF compare without case.
        let found = existing_candidate(&target, "oem5.inf", "1.2.3.4", &library).unwrap();
        assert_eq!(found.directory, library[5].directory);
    }

    struct Fixture {
        dir: tempfile::TempDir,
        copy: std::path::PathBuf,
        store_inf: std::path::PathBuf,
    }

    fn sha(bytes: &[u8]) -> String {
        hex::encode_upper(Sha256::digest(bytes))
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        let copy = dir.path().join("backups").join("backup-abc");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::create_dir_all(copy.join("package")).unwrap();
        std::fs::write(store.join("dev.inf"), b"inf body").unwrap();
        std::fs::write(store.join("dev.cat"), b"cat body").unwrap();
        let manifest = serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 2,
            "createdAt": "2026-12-12T00:00:00Z",
            "instanceId": "ROOT\\A",
            "classGuid": "{4D36E97D-E325-11CE-BFC1-08002BE10318}",
            "hardwareIds": ["PCI\\VEN_1&DEV_2"],
            "publishedInf": "oem5.inf",
            "driverVersion": "1.2.3.4",
            "driverProvider": "Vendor",
            "inf": "dev.inf",
            "catalog": "dev.cat",
            "files": [
                {"path": "dev.inf", "sha256": sha(b"inf body")},
                {"path": "dev.cat", "sha256": sha(b"cat body")},
            ],
            "inbox": null,
        }))
        .unwrap();
        std::fs::write(copy.join("manifest.json"), &manifest).unwrap();
        std::fs::write(copy.join("manifest.sha256"), sha(&manifest)).unwrap();
        Fixture {
            store_inf: store.join("dev.inf"),
            copy,
            dir,
        }
    }

    fn snapshot(root: &Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.insert(path.clone(), std::fs::read(path).unwrap());
                }
            }
        }
        files
    }

    #[test]
    fn backup_all_confirms_only_a_copy_that_matches_the_store() {
        let fixture = fixture();
        let before = snapshot(&fixture.copy);
        assert!(confirmed(&fixture.copy, &fixture.store_inf));
        assert_eq!(snapshot(&fixture.copy), before, "confirming must not write");

        // A different INF name in the store is another package.
        let other = fixture.store_inf.with_file_name("other.inf");
        std::fs::copy(&fixture.store_inf, &other).unwrap();
        assert!(!confirmed(&fixture.copy, &other));

        // The store's CAT or INF changed.
        let cat = fixture.store_inf.with_file_name("dev.cat");
        std::fs::write(&cat, b"cat changed").unwrap();
        assert!(!confirmed(&fixture.copy, &fixture.store_inf));
        std::fs::write(&cat, b"cat body").unwrap();
        assert!(confirmed(&fixture.copy, &fixture.store_inf));
        std::fs::write(&fixture.store_inf, b"inf changed").unwrap();
        assert!(!confirmed(&fixture.copy, &fixture.store_inf));
        std::fs::write(&fixture.store_inf, b"inf body").unwrap();

        // The stored hash is wrong, or the manifest changed by one byte.
        let sha_file = fixture.copy.join("manifest.sha256");
        let good = std::fs::read(&sha_file).unwrap();
        std::fs::write(&sha_file, "0".repeat(64)).unwrap();
        assert!(!confirmed(&fixture.copy, &fixture.store_inf));
        std::fs::write(&sha_file, &good).unwrap();
        let manifest_file = fixture.copy.join("manifest.json");
        let mut manifest = std::fs::read(&manifest_file).unwrap();
        manifest.push(b' ');
        std::fs::write(&manifest_file, manifest).unwrap();
        assert!(!confirmed(&fixture.copy, &fixture.store_inf));
        drop(fixture.dir);
    }

    // The host test below writes real copies of every installed OEM package; keep it out of normal runs.
    #[test]
    #[ignore = "host, owner consent: copies every installed OEM package into a tempdir; read-only towards Windows"]
    fn backs_up_every_oem_device_without_touching_existing_copies() {
        fn folders(work: &Path, prefix: &str) -> usize {
            let Ok(entries) = std::fs::read_dir(work.join("backups")) else {
                return 0;
            };
            entries
                .filter(|entry| {
                    entry
                        .as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(prefix)
                })
                .count()
        }
        fn inspect_folders(work: &Path) -> usize {
            std::fs::read_dir(work.join("packages"))
                .map(|entries| {
                    entries
                        .filter(|entry| {
                            entry
                                .as_ref()
                                .unwrap()
                                .file_name()
                                .to_string_lossy()
                                .starts_with("inspect-")
                        })
                        .count()
                })
                .unwrap_or(0)
        }
        fn with_sentinel(work: &Path) -> std::path::PathBuf {
            let sentinel = work.join("backups").join("backup-SENTINEL1");
            std::fs::create_dir_all(sentinel.join("package")).unwrap();
            std::fs::write(sentinel.join("manifest.json"), b"{\"sentinel\":true}").unwrap();
            std::fs::write(sentinel.join("manifest.sha256"), "F".repeat(64)).unwrap();
            std::fs::write(sentinel.join("package").join("x.sys"), b"payload").unwrap();
            let pending = work.join("backups").join(".pending-old");
            std::fs::create_dir_all(&pending).unwrap();
            std::fs::write(pending.join("file"), b"half a copy").unwrap();
            work.join("backups")
        }
        fn counts(report: &BackupAllReport, outcome: &str) -> usize {
            report
                .items
                .iter()
                .filter(|item| item.outcome == outcome)
                .count()
        }

        let temp = tempfile::tempdir().unwrap();
        let work = temp.path();
        let backups = with_sentinel(work);
        let sentinel_before = snapshot(&backups);

        // Run 1: normal.
        let started = std::time::Instant::now();
        let first = run(work, &AtomicBool::new(false), |_| {}).unwrap();
        let elapsed = started.elapsed();
        let saved = counts(&first, "saved");
        println!(
            "devices {}, saved {saved}, already {}, too_large {}, no_space {}, failed {}, skipped inbox {}, elapsed {elapsed:?}",
            first.total,
            counts(&first, "already_saved"),
            counts(&first, "too_large"),
            counts(&first, "no_space"),
            counts(&first, "failed"),
            first.skipped_inbox,
        );
        for failed in first.items.iter().filter(|item| item.outcome == "failed") {
            println!(
                "failed: {} {} {:?}",
                failed.device_name, failed.published_inf, failed.detail
            );
        }
        assert!(!first.cancelled);
        assert_eq!(first.items.len(), first.total);
        for saved_item in first.items.iter().filter(|item| item.outcome == "saved") {
            let directory = std::path::PathBuf::from(saved_item.directory.as_ref().unwrap());
            let listed = list_backups(work, Some(&saved_item.instance_id)).unwrap();
            let entry = listed
                .iter()
                .find(|backup| Path::new(&backup.directory) == directory)
                .expect("a saved copy is listed");
            super::super::verify_backup(
                work,
                &directory,
                entry.sha256.as_deref(),
                &saved_item.instance_id,
            )
            .expect("a saved copy verifies");
        }
        assert_eq!(folders(work, "backup-"), saved + 1);
        assert_eq!(
            folders(work, ".pending-"),
            1,
            "only the sentinel .pending-old"
        );
        assert_eq!(inspect_folders(work), 0);
        // The distinct sentinel files are all still there, byte for byte.
        let after = snapshot(&backups);
        for (path, bytes) in &sentinel_before {
            assert_eq!(after.get(path), Some(bytes), "{path:?} changed");
        }

        // Run 2: nothing is copied again.
        let second = run(work, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(second.items.iter().all(|item| matches!(
            item.outcome,
            "already_saved" | "too_large" | "no_space" | "failed"
        )));
        assert_eq!(counts(&second, "already_saved"), saved);
        assert_eq!(folders(work, "backup-"), saved + 1);

        // Run 3: cancel at the fourth device, in a fresh directory.
        let temp3 = tempfile::tempdir().unwrap();
        let backups3 = with_sentinel(temp3.path());
        let sentinel3 = snapshot(&backups3);
        let token = AtomicBool::new(false);
        let third = run(temp3.path(), &token, |progress| {
            if progress.done == 3 {
                token.store(true, Ordering::Release);
            }
        })
        .unwrap();
        assert!(third.cancelled);
        assert!(third.items.len() < third.total);
        assert_eq!(
            folders(temp3.path(), "backup-"),
            counts(&third, "saved") + 1
        );
        assert_eq!(folders(temp3.path(), ".pending-"), 1);
        assert_eq!(inspect_folders(temp3.path()), 0);
        let after3 = snapshot(&backups3);
        for (path, bytes) in &sentinel3 {
            assert_eq!(after3.get(path), Some(bytes), "{path:?} changed");
        }

        // Run 4: cancelled before the call.
        let temp4 = tempfile::tempdir().unwrap();
        let backups4 = with_sentinel(temp4.path());
        let sentinel4 = snapshot(&backups4);
        let fourth = run(temp4.path(), &AtomicBool::new(true), |_| {}).unwrap();
        assert!(fourth.cancelled && fourth.items.is_empty());
        assert_eq!(snapshot(&backups4), sentinel4);
    }
}
