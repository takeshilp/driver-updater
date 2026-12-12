use super::recovery::{PreparedBinding, RecoveryScratch, install_driver, select_driver, stage};
use crate::{inventory, packages};
use std::collections::BTreeMap;
use std::io;
use std::mem::{size_of, size_of_val};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::Duration;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;
use windows_sys::core::{GUID, w};

const DEVICE_PREFIX: &str = "ROOT\\DRIVERUPDATERLAB\\";
const ORIGINAL: &str = "usb.inf";
const REPLACEMENT: &str = "usbport.inf";

#[test]
#[ignore = "changes only a synthetic device in disposable Windows Sandbox"]
fn installs_and_rolls_back_a_single_virtual_device() {
    require_sandbox();

    check_recovery_scratch();

    let before = bindings();
    assert!(before.len() >= 15, "Sandbox baseline is incomplete");
    assert!(!before.keys().any(|id| id.starts_with(DEVICE_PREFIX)));

    let mut fixture = Fixture::new(
        GUID::from_u128(0x36fc9e60_c465_11cf_8056_444553540000),
        "USB\\UNKNOWN\0USB\\ROOT_HUB20\0\0",
    );
    fixture.install(ORIGINAL);
    let original = wait_for_binding(&fixture.id, ORIGINAL);
    assert!(!original.1.is_empty());
    super::recovery::inbox_anchor(&fixture.id, ORIGINAL, &original.1, true).unwrap();
    fixture.install(REPLACEMENT);
    let replacement = wait_for_binding(&fixture.id, REPLACEMENT);

    let mut reboot = 0;
    check(
        unsafe {
            DiRollbackDriver(
                fixture.set,
                &fixture.device,
                null_mut(),
                ROLLBACK_FLAG_NO_UI,
                &mut reboot,
            )
        },
        "Roll back driver",
    );
    assert_eq!(reboot, 0, "Rollback requires reboot");
    assert_eq!(wait_for_binding(&fixture.id, ORIGINAL), original);

    let mut after = bindings();
    assert!(after.remove(&fixture.id).is_some());
    assert_eq!(after, before, "Another device binding changed");
    let id = fixture.id.clone();
    drop(fixture);
    assert_eq!(bindings(), before, "Virtual fixture was not removed");
    println!(
        "{}: {}@{} -> {}@{} -> {}@{}. {} other bindings unchanged.",
        id,
        original.0,
        original.1,
        replacement.0,
        replacement.1,
        original.0,
        original.1,
        before.len()
    );
    let fixture_inf = Path::new(r"C:\BindingTest\oem\rzs3lwi_00c1.inf");
    if fixture_inf.is_file() {
        restore_oem_backup(fixture_inf, &before);
    }
}

fn require_sandbox() {
    assert_eq!(
        std::env::var("DRIVERUPDATER_SANDBOX_BINDING").as_deref(),
        Ok("1"),
        "Run through dev.ps1 TestBinding"
    );
    let mut account = [0u16; 256];
    let mut len = account.len() as u32;
    check(
        unsafe { GetUserNameW(account.as_mut_ptr(), &mut len) },
        "Read account",
    );
    assert_eq!(
        String::from_utf16_lossy(&account[..(len as usize - 1)]),
        "WDAGUtilityAccount",
        "Run this test only in Windows Sandbox"
    );
}

/// A package whose INF includes `ks.inf`/`wdmaudio.inf`, bound to a device by a compatible ID: backed up, updated through the real
/// elevated path, restored from the compatible-ID copy (the package is still in the driver store), and refused once the package is gone.
/// The fixture is two signed packages copied from a PC (Steam Streaming Speakers and Microphone, root-enumerated virtual audio) into
/// `C:\BindingTest\include\{speakers,microphone}` by `Invoke-SandboxBinding.ps1 -IncludeFixture`; without that folder the test does nothing.
/// The first run is also the feasibility check: portcls must start the driver on the root device in the guest. If the outcome is
/// `Partial`/`RestartRequired` with a problem code in the log, switch the fixture pair (e.g. Virtual Desktop Audio `vdvad.inf`), never the
/// assertion.
#[test]
#[ignore = "changes only a synthetic device in disposable Windows Sandbox"]
fn restores_an_include_package_bound_by_a_compatible_id() {
    use super::history;
    use super::restore_process::{DriverRequest, RestoreOutcome, RestoreRequest};
    require_sandbox();
    let root = Path::new(r"C:\BindingTest\include");
    if !root.is_dir() {
        println!("No include fixture in the guest: skipped.");
        return;
    }
    let speakers_inf = root.join(r"speakers\SteamStreamingSpeakers.inf");
    let microphone_inf = root.join(r"microphone\SteamStreamingMicrophone.inf");
    assert!(speakers_inf.is_file() && microphone_inf.is_file());
    let executable = Path::new(r"C:\BindingTest\driver-updater.exe");

    let before = bindings();
    assert!(before.len() >= 15, "Sandbox baseline is incomplete");
    // The real INFs carry `[DeviceInstall32] AddDevice = ROOT\...\0000`: installing a package makes Windows create that root device.
    let added: Vec<String> = [&speakers_inf, &microphone_inf]
        .into_iter()
        .flat_map(|inf| added_devices(inf))
        .collect();
    println!("Root devices the fixture INFs add: {added:?}.");
    assert!(!before.keys().any(|id| added.contains(id)));
    // Hardware ID of the speakers INF, compatible ID of the microphone INF: the microphone package binds through the compatible ID.
    let mut fixture = Fixture::with_compatible_ids(
        GUID::from_u128(0x4d36e96c_e325_11ce_bfc1_08002be10318),
        "ROOT\\SteamStreamingSpeakers\0\0",
        Some("ROOT\\SteamStreamingMicrophone\0\0"),
    );
    // Only the microphone is staged now: the update below stages the speakers itself and removes them again if it fails.
    let microphone = stage(&microphone_inf).unwrap();
    fixture.install(&microphone);
    let compatible = wait_for_binding(&fixture.id, &microphone);
    let live = |id: &str| {
        inventory::scan()
            .unwrap()
            .devices
            .into_iter()
            .find(|device| device.instance_id.eq_ignore_ascii_case(id))
            .unwrap()
    };
    let device = live(&fixture.id);
    println!(
        "Compatible-ID binding: matching id {:?}, problem code {:?}.",
        device.matching_device_id, device.problem_code
    );
    assert!(
        device
            .matching_device_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(r"ROOT\SteamStreamingMicrophone"))
    );

    let work = tempfile::tempdir().unwrap();
    let backup = super::backup_current(work.path(), &fixture.id, &microphone, &compatible.1)
        .expect("the compatible-ID backup must be saved");
    let directory = Path::new(&backup.directory);
    let verified = super::verify_backup(work.path(), directory, None, &fixture.id).unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    assert!(
        manifest["matchingDeviceId"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(r"ROOT\SteamStreamingMicrophone"))
    );

    // Update to the speakers (hardware match, Include) and restore the microphone copy through the elevated child: the restore finds the
    // microphone package already in the driver store and accepts the compatible-ID evidence.
    assert!(super::oem_source(&microphone).is_some());
    let snapshot = inventory::scan().unwrap();
    let report =
        packages::inspect(&microphone_inf, &work.path().join("packages"), &snapshot).unwrap();
    let [driver] = report.drivers.as_slice() else {
        panic!("expected one driver in the microphone fixture");
    };
    let bundle = work.path().join("original.zip");
    report.export_driver(driver, &bundle).unwrap();
    let original_bundle = (driver.inf_path.clone(), bundle);
    drop(report);
    exercise_oem_update(
        &speakers_inf,
        &original_bundle,
        work.path(),
        &backup,
        &fixture.id,
        &compatible,
        None,
        &added,
    );
    // Both packages may have made their root device; they hold the packages, so they go before the packages do.
    remove_devices(&added);
    assert_eq!(wait_for_binding(&fixture.id, &microphone), compatible);
    let snapshot = inventory::scan().unwrap();
    let device = live(&fixture.id);
    assert!(history::matches_driver(
        work.path(),
        &snapshot,
        &device,
        &microphone,
        &verified.expected_driver
    ));
    println!(
        "Compatible-ID restore verified: {}@{}.",
        compatible.0, compatible.1
    );

    // The speakers package (Include + hardware match) is backed up through the ordinary path.
    let speakers = stage(&speakers_inf).unwrap();
    println!("Staged {speakers}; installing it on {}.", fixture.id);
    fixture.install(&speakers);
    let installed = wait_for_binding(&fixture.id, &speakers);
    println!("Installed {installed:?}; backing it up.");
    let speakers_backup =
        super::backup_current(work.path(), &fixture.id, &speakers, &installed.1).unwrap();
    super::verify_backup(
        work.path(),
        Path::new(&speakers_backup.directory),
        None,
        &fixture.id,
    )
    .unwrap();

    // With the microphone package gone from the store, the compatible-ID copy must not bring it back.
    println!("Speakers backup verified; removing {microphone} from the store.");
    uninstall_oem(&microphone);
    println!("Removed {microphone}; restoring the compatible-ID copy must fail.");
    assert!(super::oem_source(&microphone).is_none());
    let request = RestoreRequest {
        history_id: None,
        restore_point: false,
        work: work.path().to_owned(),
        instance_id: fixture.id.clone(),
        current_inf: speakers.clone(),
        current_version: installed.1.clone(),
        action: DriverRequest::Backup {
            directory: directory.to_owned(),
            sha256: backup.sha256.clone().unwrap(),
            update: None,
        },
    };
    let child = request.spawn(executable).unwrap().unwrap();
    reply_to_restore_dialog(child.id(), true, || {});
    let refusal = dismiss_error_box(child.id());
    println!("Refused as expected: {refusal}");
    assert!(refusal.contains("нет в хранилище Windows"), "{refusal}");
    assert!(matches!(child.wait().unwrap(), RestoreOutcome::Failed));
    assert!(super::oem_source(&microphone).is_none());
    assert_eq!(wait_for_binding(&fixture.id, &speakers), installed);

    drop(fixture);
    remove_devices(&added);
    uninstall_oem(&speakers);
    let after = bindings();
    if after != before {
        println!(
            "Bindings differ after cleanup: added {:?}, missing {:?}.",
            after
                .keys()
                .filter(|id| !before.contains_key(*id))
                .collect::<Vec<_>>(),
            before
                .keys()
                .filter(|id| !after.contains_key(*id))
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(after, before, "Another device binding changed");
}

/// Instance IDs (upper case) that the INF's `[DeviceInstall32]` `AddDevice` lines name; lines with an unsubstituted `%string%` are skipped.
fn added_devices(inf: &Path) -> Vec<String> {
    let text = String::from_utf8_lossy(&std::fs::read(inf).unwrap()).into_owned();
    let mut section = String::new();
    let mut ids = Vec::new();
    for line in text.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = name.to_ascii_lowercase();
        } else if section.starts_with("deviceinstall32")
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("AddDevice")
            && let Some(id) = value.split(',').next().map(str::trim)
            && !id.is_empty()
            && !id.contains('%')
        {
            ids.push(id.to_ascii_uppercase());
        }
    }
    ids
}

#[test]
fn added_devices_reads_the_device_install_section() {
    let directory = tempfile::tempdir().unwrap();
    let inf = directory.path().join("a.inf");
    std::fs::write(
        &inf,
        "[Other]\r\nAddDevice = ROOT\\NOT\\0000,,x\r\n[DeviceInstall32]\r\n; c\r\nAddDevice = ROOT\\Steam\\0000,,Inst ; tail\r\nAddDevice = %Unresolved%,,Inst\r\n[Inst]\r\n",
    )
    .unwrap();
    assert_eq!(added_devices(&inf), [r"ROOT\STEAM\0000"]);
}

/// `map` without the given instance IDs.
fn without(mut map: BTreeMap<String, Binding>, ids: &[String]) -> BTreeMap<String, Binding> {
    for id in ids {
        map.remove(id);
    }
    map
}

/// Removes the listed root devices that exist (the ones a package's `AddDevice` made).
fn remove_devices(ids: &[String]) {
    let present = bindings();
    for id in ids.iter().filter(|id| present.contains_key(*id)) {
        let set = unsafe { SetupDiCreateDeviceInfoList(std::ptr::null(), null_mut()) };
        assert_ne!(set, INVALID_HANDLE_VALUE as HDEVINFO);
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let name: Vec<u16> = id.encode_utf16().chain([0]).collect();
        check(
            unsafe { SetupDiOpenDeviceInfoW(set, name.as_ptr(), null_mut(), 0, &mut device) },
            "Open the device made by AddDevice",
        );
        check(
            unsafe { SetupDiCallClassInstaller(DIF_REMOVE, set, &device) },
            "Remove the device made by AddDevice",
        );
        unsafe { SetupDiDestroyDeviceInfoList(set) };
        println!("Removed the root device {id}.");
    }
}

fn uninstall_oem(published: &str) {
    if super::oem_source(published).is_none() {
        return;
    }
    let name: Vec<u16> = published.encode_utf16().chain([0]).collect();
    check(
        unsafe { SetupUninstallOEMInfW(name.as_ptr(), 0, std::ptr::null()) },
        "Remove fixture package",
    );
}

fn check_recovery_scratch() {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::null;
    use windows_sys::Win32::Security::{
        CreateRestrictedToken, ImpersonateLoggedOnUser, LUA_TOKEN, RevertToSelf, TOKEN_DUPLICATE,
        TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let scratch = RecoveryScratch::new().unwrap();
    let private_file = scratch.0.join("verified.inf");
    std::fs::write(&private_file, b"verified bytes").unwrap();

    let regular = tempfile::tempdir().unwrap();
    let regular_file = regular.path().join("regular.txt");
    std::fs::write(&regular_file, b"regular bytes").unwrap();
    let mut elevated = null_mut();
    check(
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                &mut elevated,
            )
        },
        "Open Sandbox process access token",
    );
    let elevated = unsafe { OwnedHandle::from_raw_handle(elevated) };
    let mut restricted = null_mut();
    check(
        unsafe {
            CreateRestrictedToken(
                elevated.as_raw_handle(),
                LUA_TOKEN,
                0,
                null(),
                0,
                null(),
                0,
                null(),
                &mut restricted,
            )
        },
        "Create a standard-user access token",
    );
    let restricted = unsafe { OwnedHandle::from_raw_handle(restricted) };
    check(
        unsafe { ImpersonateLoggedOnUser(restricted.as_raw_handle()) },
        "Use standard-user permissions for the access test",
    );
    let regular_read = std::fs::read(&regular_file);
    let denied = [
        std::fs::read(&private_file).map(|_| ()),
        std::fs::write(&private_file, b"modified"),
        std::fs::write(scratch.0.join("injected.inf"), b"injected"),
    ];
    check(unsafe { RevertToSelf() }, "Restore Sandbox permissions");

    assert_eq!(regular_read.unwrap(), b"regular bytes");
    for access in denied {
        assert_eq!(access.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
    assert_eq!(std::fs::read(&private_file).unwrap(), b"verified bytes");
    let path = scratch.0.clone();
    drop(scratch);
    assert!(!path.exists(), "Recovery scratch directory was left behind");
    println!("Standard-user token cannot read or change the recovery scratch directory.");
}

fn restore_oem_backup(inf: &Path, before: &BTreeMap<String, Binding>) {
    const INBOX: &str = "c_swcomponent.inf";
    let mut fixture = Fixture::new(
        GUID::from_u128(0x5c4c3332_344d_483c_8739_259e934c9cc8),
        "SWC\\Razer_LWIWizard_00c1\0SWC\\VID_RAZER&Razer_LWIWizard_05AD\0SWC\\Generic\0\0",
    );
    let published = stage(inf).unwrap();
    fixture.install(&published);
    let original = wait_for_binding(&fixture.id, &published);

    let work = tempfile::tempdir().unwrap();
    let backup = super::backup_current(work.path(), &fixture.id, &published, &original.1).unwrap();
    let directory = Path::new(&backup.directory);
    super::verify_backup(work.path(), directory, None, &fixture.id).unwrap();
    let zip = Path::new(r"C:\BindingTest\update.zip");
    let candidate = if zip.is_file() {
        zip
    } else {
        Path::new(r"C:\BindingTest\update.cab")
    };
    let original_bundle = candidate.is_file().then(|| {
        let snapshot = inventory::scan().unwrap();
        let report = packages::inspect(inf, &work.path().join("packages"), &snapshot).unwrap();
        let [driver] = report.drivers.as_slice() else {
            panic!("expected one driver in the original OEM fixture");
        };
        let bundle = work.path().join("original.zip");
        report.export_driver(driver, &bundle).unwrap();
        (driver.inf_path.clone(), bundle)
    });
    if let Some(original_bundle) = &original_bundle {
        exercise_oem_update(
            candidate,
            original_bundle,
            work.path(),
            &backup,
            &fixture.id,
            &original,
            None,
            &[],
        );
    }

    fixture.install(INBOX);
    let replacement = wait_for_binding(&fixture.id, INBOX);
    let published_wide: Vec<u16> = published.encode_utf16().chain([0]).collect();
    check(
        unsafe { SetupUninstallOEMInfW(published_wide.as_ptr(), 0, std::ptr::null()) },
        "Remove unused fixture package",
    );
    assert!(super::oem_source(&published).is_none());
    let expected_sha256 = backup.sha256.as_deref().unwrap();
    let prepare = |current_inf, current_version| {
        PreparedBinding::prepare_restore(
            work.path(),
            directory,
            expected_sha256,
            &fixture.id,
            current_inf,
            current_version,
        )
    };
    assert!(prepare(&published, &original.1).is_err());
    assert!(super::oem_source(&published).is_none());

    let checksum = directory.join("manifest.sha256");
    let original_checksum = std::fs::read(&checksum).unwrap();
    std::fs::write(&checksum, "0".repeat(64)).unwrap();
    assert!(prepare(INBOX, &replacement.1).is_err());
    assert!(super::oem_source(&published).is_none());
    assert_eq!(wait_for_binding(&fixture.id, INBOX), replacement);
    std::fs::write(checksum, original_checksum).unwrap();

    drop(prepare(INBOX, &replacement.1).unwrap());
    assert!(super::oem_source(&published).is_none());
    assert_eq!(wait_for_binding(&fixture.id, INBOX), replacement);

    use super::history::{self, DriverAction};
    use super::restore_point::PointOutcome;
    use super::restore_process::{DriverRequest, RestoreOutcome, RestoreRequest};
    let executable = Path::new(r"C:\BindingTest\driver-updater.exe");
    let request = || RestoreRequest {
        history_id: None,
        restore_point: false,
        work: work.path().to_owned(),
        instance_id: fixture.id.clone(),
        current_inf: INBOX.to_owned(),
        current_version: replacement.1.clone(),
        action: DriverRequest::Backup {
            directory: directory.to_owned(),
            sha256: expected_sha256.to_owned(),
            update: None,
        },
    };
    let child = request().spawn(executable).unwrap().unwrap();
    reply_to_restore_dialog(child.id(), false, || {});
    assert!(matches!(child.wait().unwrap(), RestoreOutcome::Cancelled));
    assert!(super::oem_source(&published).is_none());
    assert_eq!(wait_for_binding(&fixture.id, INBOX), replacement);

    let child = request().spawn(executable).unwrap().unwrap();
    let source_inf = directory.join("package").join(inf.file_name().unwrap());
    let original_bytes = std::fs::read(&source_inf).unwrap();
    reply_to_restore_dialog(child.id(), true, || {
        std::fs::write(&source_inf, b"changed after verification").unwrap();
    });
    assert!(matches!(child.wait().unwrap(), RestoreOutcome::Applied));
    std::fs::write(source_inf, original_bytes).unwrap();
    let restored = wait_for_binding(&fixture.id, &published);
    assert_eq!(restored.1, original.1);
    let mut after = bindings();
    assert!(after.remove(&fixture.id).is_some());
    assert_eq!(&after, before, "Another device binding changed");

    println!(
        "OEM backup restored: {}@{} -> {}@{} -> {}@{}. {} other bindings unchanged.",
        original.0,
        original.1,
        replacement.0,
        replacement.1,
        restored.0,
        restored.1,
        before.len()
    );
    // A restore with a restore point, made by the elevated child for real. Windows' once-a-day rule can skip it, but this is the first point of
    // a fresh guest, so it must be `Created`; `Unconfirmed` (the WMI read failed) or a COM security error fails the run.
    fixture.install(INBOX);
    let inbox_binding = wait_for_binding(&fixture.id, INBOX);
    check(
        unsafe { SetupUninstallOEMInfW(published_wide.as_ptr(), 0, std::ptr::null()) },
        "Remove unused fixture package before the restore with a point",
    );
    assert!(super::oem_source(&published).is_none());
    // System protection off: the child must record `Off`, ask whether to go on without a point and, answered "Нет", change nothing.
    set_system_protection(false);
    let mut without_protection = RestoreRequest {
        history_id: None,
        restore_point: true,
        work: work.path().to_owned(),
        instance_id: fixture.id.clone(),
        current_inf: INBOX.to_owned(),
        current_version: inbox_binding.1.clone(),
        action: DriverRequest::Backup {
            directory: directory.to_owned(),
            sha256: expected_sha256.to_owned(),
            update: None,
        },
    };
    let event = history::begin_test_event(&mut without_protection, DriverAction::Restore);
    let child = without_protection.spawn(executable).unwrap().unwrap();
    let watch = approve_with_point_watch(child.id());
    assert!(matches!(child.wait().unwrap(), RestoreOutcome::Cancelled));
    drop(watch);
    let off_point = history::test_event_point(&event);
    println!("Restore point when protection is off: {off_point:?}");
    assert_eq!(
        off_point
            .expect("the child recorded no restore point")
            .outcome,
        PointOutcome::Off
    );
    assert_eq!(wait_for_binding(&fixture.id, INBOX), inbox_binding);
    set_system_protection(true);

    let mut with_point = RestoreRequest {
        history_id: None,
        restore_point: true,
        work: work.path().to_owned(),
        instance_id: fixture.id.clone(),
        current_inf: INBOX.to_owned(),
        current_version: inbox_binding.1.clone(),
        action: DriverRequest::Backup {
            directory: directory.to_owned(),
            sha256: expected_sha256.to_owned(),
            update: None,
        },
    };
    let event = history::begin_test_event(&mut with_point, DriverAction::Restore);
    let child = with_point.spawn(executable).unwrap().unwrap();
    let watch = approve_with_point_watch(child.id());
    assert!(matches!(child.wait().unwrap(), RestoreOutcome::Applied));
    drop(watch);
    let first_point = history::test_event_point(&event);
    println!("Restore point before restore: {first_point:?}");
    let first_point = first_point.expect("the child recorded no restore point");
    assert_eq!(first_point.outcome, PointOutcome::Created);
    assert_eq!(first_point.com_code, None);
    assert!(first_point.sequence.is_some());
    assert_eq!(wait_for_binding(&fixture.id, &published).1, original.1);

    if let Some(original_bundle) = &original_bundle {
        fixture.install(INBOX);
        let inbox = wait_for_binding(&fixture.id, INBOX);
        let checkpoint = super::backup_current(work.path(), &fixture.id, INBOX, &inbox.1).unwrap();
        assert!(checkpoint.inbox);
        assert_eq!(checkpoint.file_count, 0);
        let checkpoint_dir = Path::new(&checkpoint.directory);
        assert!(!checkpoint_dir.join("package").exists());
        assert!(
            super::verify_backup(work.path(), checkpoint_dir, None, &fixture.id)
                .unwrap()
                .inbox
        );
        let manifest = checkpoint_dir.join("manifest.json");
        let checksum = checkpoint_dir.join("manifest.sha256");
        let manifest_original = std::fs::read(&manifest).unwrap();
        let checksum_original = std::fs::read(&checksum).unwrap();
        let mut changed: serde_json::Value = serde_json::from_slice(&manifest_original).unwrap();
        changed["inbox"]["sha256"] = "0".repeat(64).into();
        let changed = serde_json::to_vec(&changed).unwrap();
        use sha2::{Digest, Sha256};
        std::fs::write(&manifest, &changed).unwrap();
        std::fs::write(&checksum, hex::encode_upper(Sha256::digest(&changed))).unwrap();
        assert!(super::verify_backup(work.path(), checkpoint_dir, None, &fixture.id).is_err());
        std::fs::write(manifest, manifest_original).unwrap();
        std::fs::write(checksum, checksum_original).unwrap();
        exercise_oem_update(
            candidate,
            original_bundle,
            work.path(),
            &checkpoint,
            &fixture.id,
            &inbox,
            first_point.sequence,
            &[],
        );
        println!("Windows inbox driver restored: {}@{}.", inbox.0, inbox.1);
    }
    drop(fixture);
    assert_eq!(&bindings(), before, "Virtual OEM fixture was not removed");
}

fn set_system_protection(on: bool) {
    let command = if on {
        "Enable-ComputerRestore"
    } else {
        "Disable-ComputerRestore"
    };
    let status = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("{command} -Drive 'C:\\' -ErrorAction Stop"),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "{command} failed in the guest");
}

// Test helper: each argument is a distinct piece of one scenario; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
fn exercise_oem_update(
    package: &Path,
    original_bundle: &(String, PathBuf),
    work: &Path,
    backup: &super::DriverBackup,
    instance_id: &str,
    original: &Binding,
    first_point: Option<u64>,
    // Root devices the package itself creates (`[DeviceInstall32] AddDevice`), see `added_devices`; they are left out of the comparisons
    // and logged. Every other device is still compared exactly; the old tests pass `&[]`.
    added: &[String],
) {
    use super::history::{self, DriverAction};
    use super::restore_point::PointOutcome;
    use super::restore_process::{DriverRequest, RestoreOutcome, RestoreRequest, UpdateSource};
    let snapshot = inventory::scan().unwrap();
    let report = packages::inspect(package, &work.join("packages"), &snapshot).unwrap();
    let driver = report
        .drivers
        .iter()
        .find(|driver| {
            driver.candidates.iter().any(|candidate| {
                candidate.instance_id == instance_id && candidate.match_kind == "hardware"
            })
        })
        .unwrap();
    let expected_fingerprint = super::package_fingerprint(driver).unwrap();
    let update_name = Path::new(&driver.inf_path)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let transfer = tempfile::tempdir_in(work).unwrap();
    let bundle = transfer.path().join("transfer.zip");
    report.export_driver(driver, &bundle).unwrap();
    drop(report);

    assert_ne!(original_bundle.0, update_name);
    let archive = transfer.path().join("offline-set.zip");
    let entries = [
        original_bundle.clone(),
        (update_name.clone(), bundle.clone()),
    ];
    packages::offline::write(&archive, &entries).unwrap();
    let extracted = packages::offline::read(&archive, transfer.path()).unwrap();
    let [(original_name, _), (selected_name, selected)] = extracted.as_slice() else {
        panic!("expected two drivers in the imported offline set");
    };
    assert_eq!(original_name, &original_bundle.0);
    assert_eq!(selected_name, &update_name);
    let report = packages::inspect(selected, &work.join("packages"), &snapshot).unwrap();
    report.require_portable_bundle().unwrap();
    let [driver] = report.drivers.as_slice() else {
        panic!("expected one driver in the imported bundle");
    };
    let matched = driver
        .candidates
        .iter()
        .find(|candidate| {
            candidate.instance_id == instance_id && candidate.match_kind == "hardware"
        })
        .unwrap();
    assert!(driver.files_verified && driver.issues.is_empty());
    let fingerprint = super::package_fingerprint(driver).unwrap();
    assert_eq!(fingerprint, expected_fingerprint);
    println!("Verified two-driver offline set and exact device match for {selected_name}.");
    if package
        .extension()
        .is_some_and(|extension| extension == "cab")
    {
        std::fs::copy(&bundle, r"C:\BindingResult\portable-update.zip").unwrap();
    } else {
        println!("Verified a bundle brought from a separate guest.");
    }

    let device = super::current_binding(&snapshot, instance_id, &original.0, &original.1).unwrap();
    let plan = super::preview(device, driver, matched, &report).unwrap();
    assert_eq!(plan.blockers, ["backup_not_created"]);
    let source = report.driver_source(driver).unwrap();
    crate::packages::approved_install_source(work, &source).unwrap();
    if !backup.inbox {
        let staged = super::recovery::StagedOem::new(&source).unwrap();
        let stage_name = staged.name.clone();
        assert!(super::oem_source(&stage_name).is_some());
        drop(staged);
        assert!(super::oem_source(&stage_name).is_none());
    }
    let backup_path = Path::new(&backup.directory);
    let sha256 = backup.sha256.as_deref().unwrap();
    let check_preparation = |directory, fingerprint| {
        PreparedBinding::prepare_update(
            super::recovery::UpdateBackup {
                work,
                directory,
                sha256,
            },
            &source,
            fingerprint,
            instance_id,
            &original.0,
            &original.1,
        )
    };
    let invalid_fingerprint = "0".repeat(64);
    assert!(check_preparation(backup_path, &invalid_fingerprint).is_err());
    assert!(
        check_preparation(&backup_path.with_file_name("backup-missing"), &fingerprint).is_err()
    );
    let target_version = driver.driver_version.as_deref().unwrap();
    let request = |current: &Binding, update| RestoreRequest {
        history_id: None,
        restore_point: false,
        work: work.to_owned(),
        instance_id: instance_id.to_owned(),
        current_inf: current.0.clone(),
        current_version: current.1.clone(),
        action: DriverRequest::Backup {
            directory: Path::new(&backup.directory).to_owned(),
            sha256: backup.sha256.clone().unwrap(),
            update,
        },
    };
    let executable = Path::new(r"C:\BindingTest\driver-updater.exe");
    let update = || {
        Some(UpdateSource {
            path: source.clone(),
            fingerprint: fingerprint.clone(),
        })
    };
    let before = without(bindings(), added);
    let first = request(original, update())
        .spawn(executable)
        .unwrap()
        .unwrap();
    reply_to_restore_dialog(first.id(), false, || {});
    assert!(matches!(first.wait().unwrap(), RestoreOutcome::Cancelled));
    assert_eq!(without(bindings(), added), before);

    // With the first point's number the update also asks for a restore point. Windows' once-a-day rule normally skips it, which proves the
    // `skipped` branch of the WMI classification against the real service.
    let mut installed = request(original, update());
    let event = first_point.map(|_| {
        installed.restore_point = true;
        history::begin_test_event(&mut installed, DriverAction::Update)
    });
    let installed = installed.spawn(executable).unwrap().unwrap();
    let watch = event
        .is_some()
        .then(|| approve_with_point_watch(installed.id()));
    if watch.is_none() {
        reply_to_restore_dialog(installed.id(), true, || {});
    }
    assert!(matches!(installed.wait().unwrap(), RestoreOutcome::Applied));
    drop(watch);
    if let (Some(event), Some(first)) = (event, first_point) {
        let point = history::test_event_point(&event);
        println!("Restore point before update: {point:?}");
        let point = point.expect("the child recorded no restore point");
        assert!(matches!(
            point.outcome,
            PointOutcome::Skipped | PointOutcome::Created
        ));
        assert_eq!(point.com_code, None);
        if point.outcome == PointOutcome::Skipped {
            assert_eq!(point.sequence, Some(first));
        }
    }
    let mut after = bindings();
    for id in added {
        if let Some(binding) = after.get(id) {
            println!("Root device made by the package's AddDevice: {id} = {binding:?}.");
        }
    }
    let mut after = without(std::mem::take(&mut after), added);
    let updated = after.get(instance_id).unwrap().clone();
    assert_ne!(updated.0, original.0);
    assert_eq!(updated.1, target_version);
    after.insert(instance_id.to_owned(), original.clone());
    assert_eq!(after, before);

    let restored = request(&updated, None).spawn(executable).unwrap().unwrap();
    reply_to_restore_dialog(restored.id(), true, || {});
    assert!(matches!(restored.wait().unwrap(), RestoreOutcome::Applied));
    assert_eq!(without(bindings(), added), before);
    println!(
        "OEM update installed and rolled back: {} -> {} -> {}.",
        original.1, target_version, original.1
    );
}

fn reply_to_restore_dialog(process_id: u32, approve: bool, before_reply: impl FnOnce()) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, GetDlgItem, GetWindowThreadProcessId, IDNO, IDYES, PostMessageW, WM_COMMAND,
    };

    assert_ne!(process_id, 0);
    for _ in 0..250 {
        let window =
            unsafe { FindWindowW(w!("#32770"), w!("Изменение драйвера")) };
        if !window.is_null() {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(window, &mut pid) };
            let button = if approve { IDYES } else { IDNO };
            let control = unsafe { GetDlgItem(window, button) };
            if pid == process_id && !control.is_null() {
                before_reply();
                check(
                    unsafe { PostMessageW(window, WM_COMMAND, button as usize, control as isize) },
                    "Reply to the isolated restore confirmation",
                );
                return;
            }
        }
        sleep(Duration::from_millis(50));
    }
    panic!("No restore confirmation appeared for process {process_id}");
}

/// Waits for the child's MB_OK error box (a dialog without a Yes button), returns its text and closes it. The box's only button is not
/// always `IDOK`, and its HWND may equal the confirmation's, so `approve_with_point_watch` cannot be used here.
fn dismiss_error_box(process_id: u32) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetDlgItem, GetWindowTextW, IDCANCEL, IDOK, IDYES,
    };

    for _ in 0..600 {
        if let Some(window) = restore_dialog(process_id)
            && unsafe { GetDlgItem(window as *mut std::ffi::c_void, IDYES) }.is_null()
        {
            // 0xFFFF is the id of a message box's text control.
            let text = unsafe { GetDlgItem(window as *mut std::ffi::c_void, 0xFFFF) };
            let mut buffer = [0u16; 1024];
            let length =
                unsafe { GetWindowTextW(text, buffer.as_mut_ptr(), buffer.len() as i32) } as usize;
            assert!(
                press(window, IDOK) || press(window, IDCANCEL),
                "The error box has no OK button"
            );
            return String::from_utf16_lossy(&buffer[..length]);
        }
        sleep(Duration::from_millis(100));
    }
    panic!("No error box appeared for process {process_id}");
}

/// Stops the failure-prompt watcher of `approve_with_point_watch` when dropped.
struct PointWatch(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for PointWatch {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn restore_dialog(process_id: u32) -> Option<usize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};

    let window = unsafe { FindWindowW(w!("#32770"), w!("Изменение драйвера")) };
    if window.is_null() {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    (pid == process_id).then_some(window as usize)
}

/// Presses the button; false when the dialog has no such control (or is gone).
fn press(window: usize, button: i32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetDlgItem, PostMessageW, WM_COMMAND};

    let window = window as *mut std::ffi::c_void;
    let control = unsafe { GetDlgItem(window, button) };
    !control.is_null()
        && unsafe { PostMessageW(window, WM_COMMAND, button as usize, control as isize) } != 0
}

/// Approves the confirmation of a child that also makes a restore point. A watcher then answers any later dialog of that child (the point failed,
/// or timed out) with No, or OK when there is no No, so a failed point ends the cycle as cancelled at once instead of hanging the run: the checks
/// that follow need `Created` and fail with the printed record.
fn approve_with_point_watch(process_id: u32) -> PointWatch {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDNO, IDOK, IDYES};

    assert_ne!(process_id, 0);
    let mut first = None;
    for _ in 0..250 {
        if let Some(window) = restore_dialog(process_id)
            && press(window, IDYES)
        {
            first = Some(window);
            break;
        }
        sleep(Duration::from_millis(50));
    }
    let first = first
        .unwrap_or_else(|| panic!("No restore confirmation appeared for process {process_id}"));
    let done = Arc::new(AtomicBool::new(false));
    let flag = done.clone();
    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            if let Some(window) = restore_dialog(process_id)
                && window != first
                && !press(window, IDNO)
            {
                press(window, IDOK);
            }
            sleep(Duration::from_millis(100));
        }
    });
    PointWatch(done)
}

type Binding = (String, String);

fn bindings() -> BTreeMap<String, Binding> {
    inventory::scan()
        .unwrap()
        .devices
        .into_iter()
        // shortcut: a restore point makes Windows add a volume snapshot device (`STORAGE\VOLUMESNAPSHOT\...`) that stays; it is the point's own effect,
        // not a driver binding, so it is left out of the baseline comparison. Upgrade: none planned.
        .filter(|device| {
            device.is_present
                && !device
                    .instance_id
                    .to_ascii_uppercase()
                    .starts_with(r"STORAGE\VOLUMESNAPSHOT\")
        })
        .map(|device| {
            let inf = device
                .driver_inf_path
                .unwrap_or_default()
                .to_ascii_lowercase();
            let version = device.driver_version.unwrap_or_default();
            (device.instance_id.to_ascii_uppercase(), (inf, version))
        })
        .collect()
}

fn wait_for_binding(id: &str, inf: &str) -> Binding {
    for _ in 0..20 {
        if let Some(binding) = bindings().remove(id).filter(|binding| binding.0 == inf) {
            return binding;
        }
        sleep(Duration::from_millis(250));
    }
    panic!("Expected {inf} on {id}, observed {:?}", bindings().get(id));
}

fn check(result: i32, operation: &str) {
    if result == 0 {
        panic!("{operation}: {}", io::Error::last_os_error());
    }
}

struct Fixture {
    set: HDEVINFO,
    device: SP_DEVINFO_DATA,
    id: String,
}

impl Fixture {
    fn new(class: GUID, hardware_ids: &str) -> Self {
        Self::with_compatible_ids(class, hardware_ids, None)
    }

    /// `hardware_ids` and `compatible_ids` are double-NUL-terminated lists, as `new` takes them.
    fn with_compatible_ids(class: GUID, hardware_ids: &str, compatible_ids: Option<&str>) -> Self {
        let set = unsafe { SetupDiCreateDeviceInfoList(&class, null_mut()) };
        assert_ne!(set, INVALID_HANDLE_VALUE as HDEVINFO);
        let mut fixture = Self {
            set,
            device: SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            },
            id: String::new(),
        };
        check(
            unsafe {
                SetupDiCreateDeviceInfoW(
                    set,
                    w!("DRIVERUPDATERLAB"),
                    &class,
                    std::ptr::null(),
                    null_mut(),
                    DICD_GENERATE_ID,
                    &mut fixture.device,
                )
            },
            "Create virtual device",
        );
        let ids: Vec<u16> = hardware_ids.encode_utf16().collect();
        check(
            unsafe {
                SetupDiSetDeviceRegistryPropertyW(
                    set,
                    &mut fixture.device,
                    SPDRP_HARDWAREID,
                    ids.as_ptr().cast(),
                    size_of_val(ids.as_slice()) as u32,
                )
            },
            "Set fixture hardware IDs",
        );
        if let Some(compatible_ids) = compatible_ids {
            let ids: Vec<u16> = compatible_ids.encode_utf16().collect();
            check(
                unsafe {
                    SetupDiSetDeviceRegistryPropertyW(
                        set,
                        &mut fixture.device,
                        SPDRP_COMPATIBLEIDS,
                        ids.as_ptr().cast(),
                        size_of_val(ids.as_slice()) as u32,
                    )
                },
                "Set fixture compatible IDs",
            );
        }
        let mut id = [0u16; 256];
        let mut len = 0;
        check(
            unsafe {
                SetupDiGetDeviceInstanceIdW(
                    set,
                    &fixture.device,
                    id.as_mut_ptr(),
                    id.len() as u32,
                    &mut len,
                )
            },
            "Read fixture instance ID",
        );
        let id = String::from_utf16_lossy(&id[..(len as usize - 1)]).to_ascii_uppercase();
        assert!(id.starts_with(DEVICE_PREFIX));
        fixture.id = id;
        check(
            unsafe { SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, &fixture.device) },
            "Register fixture",
        );
        fixture
    }

    fn install(&mut self, inf: &str) {
        let driver = select_driver(self.set, &mut self.device, inf).unwrap();
        assert!(
            !install_driver(self.set, &self.device, &driver).unwrap(),
            "{inf} requires reboot"
        );
        check(
            unsafe { SetupDiDestroyDriverInfoList(self.set, &self.device, SPDIT_COMPATDRIVER) },
            "Clear compatible driver list",
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        unsafe {
            if !self.id.is_empty() {
                SetupDiCallClassInstaller(DIF_REMOVE, self.set, &self.device);
            }
            SetupDiDestroyDeviceInfoList(self.set);
        }
    }
}
