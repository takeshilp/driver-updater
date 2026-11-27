use crate::inventory;
use std::collections::BTreeMap;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::null_mut;
use std::thread::sleep;
use std::time::Duration;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;
use windows_sys::core::{GUID, w};

const DEVICE_PREFIX: &str = "ROOT\\DRIVERUPDATERLAB\\";
const ORIGINAL: &str = "usb.inf";
const REPLACEMENT: &str = "usbport.inf";

#[test]
#[ignore = "changes only a synthetic device in disposable Windows Sandbox"]
fn installs_and_rolls_back_a_single_virtual_device() {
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

fn restore_oem_backup(inf: &Path, before: &BTreeMap<String, Binding>) {
    const INBOX: &str = "c_swcomponent.inf";
    let mut fixture = Fixture::new(
        GUID::from_u128(0x5c4c3332_344d_483c_8739_259e934c9cc8),
        "SWC\\Razer_LWIWizard_00c1\0SWC\\Generic\0\0",
    );
    let published = stage(inf);
    fixture.install(&published);
    let original = wait_for_binding(&fixture.id, &published);

    let work = tempfile::tempdir().unwrap();
    let backup = super::backup_current(work.path(), &fixture.id, &published, &original.1).unwrap();
    let directory = Path::new(&backup.directory);
    super::verify_backup(work.path(), directory, None, &fixture.id).unwrap();

    fixture.install(INBOX);
    let replacement = wait_for_binding(&fixture.id, INBOX);
    let published_wide: Vec<u16> = published.encode_utf16().chain([0]).collect();
    check(
        unsafe { SetupUninstallOEMInfW(published_wide.as_ptr(), 0, std::ptr::null()) },
        "Remove unused fixture package",
    );
    assert!(super::oem_source(&published).is_none());
    let restored_inf = stage(&directory.join("package").join(inf.file_name().unwrap()));
    fixture.install(&restored_inf);
    let restored = wait_for_binding(&fixture.id, &restored_inf);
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
    drop(fixture);
    assert_eq!(&bindings(), before, "Virtual OEM fixture was not removed");
}

fn stage(inf: &Path) -> String {
    let path: Vec<u16> = inf.as_os_str().encode_wide().chain([0]).collect();
    let mut destination = [0u16; 260];
    check(
        unsafe {
            SetupCopyOEMInfW(
                path.as_ptr(),
                std::ptr::null(),
                SPOST_PATH,
                0,
                destination.as_mut_ptr(),
                destination.len() as u32,
                null_mut(),
                null_mut(),
            )
        },
        "Stage signed OEM package",
    );
    let end = destination.iter().position(|&char| char == 0).unwrap();
    let path = String::from_utf16(&destination[..end]).unwrap();
    let name = Path::new(&path).file_name().unwrap().to_str().unwrap();
    assert_eq!(
        super::rollback_state(Some(name), |_| true),
        "source_available"
    );
    name.to_ascii_lowercase()
}

type Binding = (String, String);

fn bindings() -> BTreeMap<String, Binding> {
    inventory::scan()
        .unwrap()
        .devices
        .into_iter()
        .filter(|device| device.is_present)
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
        let mut params = SP_DEVINSTALL_PARAMS_W {
            cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
            Flags: DI_ENUMSINGLEINF | DI_QUIETINSTALL,
            FlagsEx: DI_FLAGSEX_ALLOWEXCLUDEDDRVS,
            ..Default::default()
        };
        let len = unsafe {
            GetWindowsDirectoryW(
                params.DriverPath.as_mut_ptr(),
                params.DriverPath.len() as u32,
            )
        };
        let suffix: Vec<u16> = format!("\\INF\\{inf}\0").encode_utf16().collect();
        let end = len as usize + suffix.len();
        assert!(len > 0 && end <= params.DriverPath.len());
        params.DriverPath[len as usize..end].copy_from_slice(&suffix);
        check(
            unsafe { SetupDiSetDeviceInstallParamsW(self.set, &self.device, &params) },
            "Limit driver list to one INF",
        );
        check(
            unsafe { SetupDiBuildDriverInfoList(self.set, &mut self.device, SPDIT_COMPATDRIVER) },
            "Build compatible driver list",
        );
        let mut driver = SP_DRVINFO_DATA_V2_W {
            cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
            ..Default::default()
        };
        check(
            unsafe {
                SetupDiEnumDriverInfoW(self.set, &self.device, SPDIT_COMPATDRIVER, 0, &mut driver)
            },
            "Select compatible driver",
        );
        let mut reboot = 0;
        check(
            unsafe { DiInstallDevice(null_mut(), self.set, &self.device, &driver, 0, &mut reboot) },
            "Install driver on fixture",
        );
        assert_eq!(reboot, 0, "{inf} requires reboot");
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
