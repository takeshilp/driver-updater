//! An optional Windows restore point made by the elevated child just before a driver change (docs/restore-point.md).
//! The only function that reaches Windows is `real`; a debug build never gets there. The record that ends up in the journal is display only:
//! nothing ever rolls back to a point or deletes one.
// shortcut: END_SYSTEM_CHANGE is sent right after BEGIN_SYSTEM_CHANGE, not after the driver change, so no open point survives a crash; the point is
// still taken at BEGIN. Upgrade: END after the change if a point is found to miss something.
// shortcut: after `timed_out` the child exits while the point thread may still be inside SRSetRestorePointW; the snapshot is made by the service and
// may still appear. Nothing is killed on purpose. Upgrade: none planned.
// shortcut: a failed WMI read of the point list gives `unconfirmed` (the sequence number is shown, "new" is not claimed). Upgrade: a description and
// time fallback if `unconfirmed` shows up on real machines.
// shortcut: srclient.dll is never freed (the child is short-lived). Upgrade: FreeLibrary if the module ever outlives one change.
// shortcut: no rate limit of our own; with SystemRestorePointCreationFrequency set to 0 every checked change makes a point. Upgrade: a limit if
// that is reported.
// shortcut: CoInitializeSecurity is process-wide, so it (and the implicit MTA) also reaches class and co-installers that Windows runs in this process
// during DiInstallDevice / DiRollbackDriver. Verified only on the synthetic sandbox device. Upgrade: make the point in a separate elevated child if a
// real installer misbehaves with the box checked.
// shortcut: the point is made after `prepare`, so it also holds the staging copy under C:\Windows\DriverUpdater-<hex>; this is harmless. Upgrade: none
// planned.
use serde::{Deserialize, Deserializer, Serialize};
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;
use windows::Win32::System::Com::{
    CoGetObject, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPPARAMS, IDispatch,
};
use windows::Win32::System::Ole::{DISPID_NEWENUM, IEnumVARIANT};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PCWSTR, w};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorDacl, GetSecurityDescriptorGroup, GetSecurityDescriptorOwner,
    InitializeSecurityDescriptor, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
    SetSecurityDescriptorGroup, SetSecurityDescriptorOwner,
};
use windows_sys::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoInitializeSecurity, CoUninitialize, EOAC_DISABLE_AAA,
    EOAC_NO_CUSTOM_MARSHAL, RPC_C_AUTHN_LEVEL_PKT_PRIVACY, RPC_C_IMP_LEVEL_IDENTIFY,
};

/// How long the child waits for Windows to make the point.
const POINT_WAIT: Duration = Duration::from_secs(10 * 60);
/// `szDescription` holds 256 UTF-16 units including the NUL.
const MAX_UNITS: usize = 255;
const BEGIN_SYSTEM_CHANGE: u32 = 100;
const END_SYSTEM_CHANGE: u32 = 101;
const DEVICE_DRIVER_INSTALL: u32 = 10;
/// `STATEMGRSTATUS.nStatus` when the System Restore service is disabled.
const SERVICE_DISABLED: u32 = 1058;
const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
const SEQUENCE_LIMIT: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PointOutcome {
    Created,
    Skipped,
    Unconfirmed,
    Off,
    Failed,
    TimedOut,
    /// Records from a later build; this build never produces it.
    #[serde(other)]
    Unknown,
}

impl PointOutcome {
    /// The driver change goes on without asking.
    pub(crate) fn proceeds(self) -> bool {
        matches!(self, Self::Created | Self::Skipped | Self::Unconfirmed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RestorePoint {
    pub outcome: PointOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    /// A Windows status code of a failed BEGIN; a missing library, a debug build or a panicked thread have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u32>,
    /// The HRESULT when the child's `CoInitializeSecurity` failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub com_code: Option<i32>,
}

impl RestorePoint {
    fn of(outcome: PointOutcome) -> Self {
        Self {
            outcome,
            sequence: None,
            code: None,
            com_code: None,
        }
    }

    /// The reason shown in the elevated prompt when the point could not be made.
    pub(crate) fn reason(&self) -> String {
        match (self.outcome, self.code) {
            (PointOutcome::Off, _) => "защита системы отключена".into(),
            (_, Some(code)) => format!("ошибка Windows {code}"),
            _ => "Windows вернула ошибку".into(),
        }
    }
}

/// A journal record keeps the point only if it reads as one: a bad value becomes `None` and never drops the whole event.
pub(crate) fn lenient<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RestorePoint>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

// ---------- the description ----------

/// `Driver Updater: <device name>`: control characters removed, at most 255 UTF-16 units, never cut inside a surrogate pair.
pub(super) fn description(device_name: &str) -> String {
    let prefix = "Driver Updater: ";
    let name = super::restore_process::plain_name(device_name);
    let mut used = prefix.len();
    let kept: String = name
        .chars()
        .take_while(|ch| {
            used += ch.len_utf16();
            used <= MAX_UNITS
        })
        .collect();
    format!("{prefix}{kept}")
}

/// The description as the NUL-terminated field of `RestorePointInfo`; longer text is cut.
fn units(description: &str) -> [u16; 256] {
    let mut field = [0u16; 256];
    for (slot, unit) in field
        .iter_mut()
        .zip(description.encode_utf16().take(MAX_UNITS))
    {
        *slot = unit;
    }
    field
}

// ---------- reading what Windows says ----------

/// The outcome of a failed BEGIN from `STATEMGRSTATUS.nStatus`: 1058 is protection off, anything else a failure with its number.
fn outcome_of(status: u32) -> (PointOutcome, Option<u32>) {
    if status == SERVICE_DISABLED {
        (PointOutcome::Off, None)
    } else {
        (PointOutcome::Failed, Some(status))
    }
}

/// Told apart, after a good BEGIN, whether Windows made a new point or answered "success" for an earlier one (its once-a-day rule):
/// a number above every one listed before the call is new.
fn classify(sequence: u64, max_before: Option<u64>) -> PointOutcome {
    match max_before {
        Some(max) if sequence > max => PointOutcome::Created,
        Some(_) => PointOutcome::Skipped,
        None => PointOutcome::Unconfirmed,
    }
}

// ---------- the bounded wait ----------

/// Makes the point for a change of this device. A debug build never reaches Windows.
pub(super) fn create(description: &str) -> RestorePoint {
    if cfg!(debug_assertions) {
        return RestorePoint::of(PointOutcome::Failed);
    }
    let description = description.to_owned();
    let mut point = create_with(POINT_WAIT, move || real(&description));
    point.com_code = com_security();
    point
}

/// Runs `make` on its own thread and waits at most `wait`. A closure that panics is a failure without a code.
fn create_with(
    wait: Duration,
    make: impl FnOnce() -> RestorePoint + Send + 'static,
) -> RestorePoint {
    let (sender, receiver) = channel();
    let spawned = std::thread::Builder::new()
        .name("restore-point".into())
        .spawn(move || {
            let _ = sender.send(make());
        });
    if spawned.is_err() {
        return RestorePoint::of(PointOutcome::Failed);
    }
    match receiver.recv_timeout(wait) {
        Ok(point) => point,
        Err(RecvTimeoutError::Timeout) => RestorePoint::of(PointOutcome::TimedOut),
        Err(RecvTimeoutError::Disconnected) => RestorePoint::of(PointOutcome::Failed),
    }
}

// ---------- the real system ----------

// `RESTOREPOINTINFOW` and `STATEMGRSTATUS` are packed in the SDK; they are declared here because the `windows` crate's own call links sfc.dll.
#[repr(C, packed(1))]
struct RestorePointInfo {
    event: u32,
    kind: u32,
    sequence: i64,
    description: [u16; 256],
}

#[repr(C, packed(1))]
struct ManagerStatus {
    status: u32,
    sequence: i64,
}

type SrSet = unsafe extern "system" fn(*const RestorePointInfo, *mut ManagerStatus) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> Option<SrSet>;
}

/// `SRSetRestorePointW` from System32's srclient.dll, loaded by hand because this exe never links it.
fn load_set() -> Option<SrSet> {
    let name: Vec<u16> = "srclient.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a fixed name searched in System32 only; the symbol has the documented signature (`SrSet`).
    unsafe {
        let module = LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if module.is_null() {
            return None;
        }
        GetProcAddress(module, c"SRSetRestorePointW".as_ptr().cast())
    }
}

/// One call; whether it succeeded and the status Windows wrote.
fn call(set: SrSet, event: u32, sequence: i64, description: &str) -> (bool, u32, i64) {
    let info = RestorePointInfo {
        event,
        kind: DEVICE_DRIVER_INSTALL,
        sequence,
        description: units(description),
    };
    let mut status = ManagerStatus {
        status: 0,
        sequence: 0,
    };
    // SAFETY: both structs are alive and have the packed layout the API wants.
    let ok = unsafe { set(&info, &mut status) } != 0;
    let (code, number) = (status.status, status.sequence);
    (ok, code, number)
}

/// A multithreaded apartment for the point thread (the keeper thread makes the process's one; this joins it).
struct Apartment(bool);

impl Apartment {
    fn new() -> Self {
        // SAFETY: plain COM initialisation of the current thread.
        Self(unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) } >= 0)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: paired with the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}

fn real(description: &str) -> RestorePoint {
    if cfg!(debug_assertions) {
        return RestorePoint::of(PointOutcome::Failed);
    }
    let _apartment = Apartment::new();
    let Some(set) = load_set() else {
        return RestorePoint::of(PointOutcome::Failed);
    };
    // `None` when the list cannot be read; `Some(0)` for an empty list.
    let before = max_sequence().ok();
    let (ok, status, number) = call(set, BEGIN_SYSTEM_CHANGE, 0, description);
    if !ok {
        let (outcome, code) = outcome_of(status);
        return RestorePoint {
            code,
            ..RestorePoint::of(outcome)
        };
    }
    // The point is taken at BEGIN; END at once, so nothing stays open (see the shortcut at the top).
    let _ = call(set, END_SYSTEM_CHANGE, number, description);
    let sequence = u64::try_from(number).unwrap_or(0);
    RestorePoint {
        sequence: Some(sequence),
        ..RestorePoint::of(classify(sequence, before))
    }
}

// ---------- the late-bound WMI read ----------

fn dispatch_id(object: &IDispatch, name: &str) -> windows::core::Result<i32> {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let names = [PCWSTR(wide.as_ptr())];
    let mut id = 0;
    // SAFETY: one NUL-terminated name that outlives the call and one output slot.
    unsafe { object.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, 0, &mut id)? };
    Ok(id)
}

fn invoke(
    object: &IDispatch,
    id: i32,
    flags: windows::Win32::System::Com::DISPATCH_FLAGS,
    arguments: &mut [VARIANT],
) -> windows::core::Result<VARIANT> {
    let parameters = DISPPARAMS {
        rgvarg: arguments.as_mut_ptr(),
        cArgs: arguments.len() as u32,
        ..Default::default()
    };
    let mut result = VARIANT::default();
    // SAFETY: the argument array and the result outlive the call; no exception or argument-error output is asked for.
    unsafe {
        object.Invoke(
            id,
            &GUID::zeroed(),
            0,
            flags,
            &parameters,
            Some(&mut result as *mut VARIANT),
            None,
            None,
        )?
    };
    Ok(result)
}

fn property(object: &IDispatch, name: &str) -> windows::core::Result<VARIANT> {
    invoke(
        object,
        dispatch_id(object, name)?,
        DISPATCH_PROPERTYGET,
        &mut [],
    )
}

/// The highest `SequenceNumber` of `root\default:SystemRestore` (0 for an empty list). Read only; it needs administrator rights.
fn max_sequence() -> windows::core::Result<u64> {
    // SAFETY: COM calls on interfaces created here, on this thread's apartment.
    unsafe {
        let services: IDispatch = CoGetObject(
            w!("winmgmts:{impersonationLevel=impersonate}!root/default"),
            None,
        )?;
        let mut query = [VARIANT::from("SELECT SequenceNumber FROM SystemRestore")];
        let set = IDispatch::try_from(&invoke(
            &services,
            dispatch_id(&services, "ExecQuery")?,
            DISPATCH_METHOD,
            &mut query,
        )?)?;
        let unknown = windows::core::IUnknown::try_from(&invoke(
            &set,
            DISPID_NEWENUM,
            DISPATCH_PROPERTYGET,
            &mut [],
        )?)?;
        let items = unknown.cast::<IEnumVARIANT>()?;
        let mut max = 0u64;
        for _ in 0..SEQUENCE_LIMIT {
            let mut item = [VARIANT::default()];
            let mut fetched = 0u32;
            items.Next(&mut item, &mut fetched).ok()?;
            if fetched == 0 {
                break;
            }
            let object = IDispatch::try_from(&item[0])?;
            let number = i64::try_from(&property(&object, "SequenceNumber")?)?;
            max = max.max(u64::try_from(number).unwrap_or(0));
        }
        Ok(max)
    }
}

// ---------- COM security of the child ----------

/// Who may call back into a process that asks System Restore for a point: LocalService, NetworkService, principal self, SYSTEM and
/// Administrators (Microsoft's sample "Using System Restore"); owner and group Administrators.
const COM_SDDL: &str =
    "O:BAG:BAD:(A;;0x1;;;LS)(A;;0x1;;;NS)(A;;0x1;;;PS)(A;;0x1;;;SY)(A;;0x1;;;BA)";

/// An absolute security descriptor (`CoInitializeSecurity` does not take the self-relative one the SDDL conversion makes). It points into the
/// converted self-relative buffer, which this owns and frees.
struct AbsoluteSd {
    descriptor: Box<SECURITY_DESCRIPTOR>,
    relative: *mut c_void,
}

impl AbsoluteSd {
    fn pointer(&self) -> *mut c_void {
        (&*self.descriptor as *const SECURITY_DESCRIPTOR)
            .cast_mut()
            .cast()
    }
}

impl Drop for AbsoluteSd {
    fn drop(&mut self) {
        // SAFETY: the buffer the SDDL conversion allocated; nothing uses it after the drop.
        unsafe { LocalFree(self.relative) };
    }
}

fn last_hresult() -> i32 {
    let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
    (0x8007_0000 | (code & 0xFFFF)) as i32
}

fn com_sd() -> Result<AbsoluteSd, i32> {
    let sddl: Vec<u16> = COM_SDDL.encode_utf16().chain([0]).collect();
    let mut relative = null_mut();
    // SAFETY: the string is NUL-terminated and outlives the call; `relative` is freed by `AbsoluteSd::drop` on every path from here.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut relative,
            null_mut(),
        )
    } == 0
    {
        return Err(last_hresult());
    }
    let sd = AbsoluteSd {
        descriptor: Box::new(SECURITY_DESCRIPTOR::default()),
        relative,
    };
    let (mut owner, mut group, mut dacl) = (null_mut(), null_mut(), null_mut());
    let (mut present, mut defaulted) = (0, 0);
    // SAFETY: `relative` is a valid self-relative descriptor and `sd.descriptor` a zeroed one of the right size; the pointers set below stay
    // valid as long as `sd`.
    let ok = unsafe {
        GetSecurityDescriptorOwner(relative, &mut owner, &mut defaulted) != 0
            && GetSecurityDescriptorGroup(relative, &mut group, &mut defaulted) != 0
            && GetSecurityDescriptorDacl(relative, &mut present, &mut dacl, &mut defaulted) != 0
            && InitializeSecurityDescriptor(sd.pointer(), 1 /* SECURITY_DESCRIPTOR_REVISION */) != 0
            && SetSecurityDescriptorOwner(sd.pointer(), owner, 0) != 0
            && SetSecurityDescriptorGroup(sd.pointer(), group, 0) != 0
            && SetSecurityDescriptorDacl(sd.pointer(), 1, dacl, 0) != 0
    };
    if ok { Ok(sd) } else { Err(last_hresult()) }
}

/// The HRESULT of the child's `CoInitializeSecurity` (0 is good).
static COM_SECURITY: OnceLock<i32> = OnceLock::new();

/// The HRESULT when it failed, so a broken setup shows on the point instead of only in a sandbox run.
fn com_security() -> Option<i32> {
    COM_SECURITY.get().copied().filter(|&code| code < 0)
}

/// Sets the process-wide COM security a restore point needs, from a thread `com-keeper` that then parks for the life of the process so its
/// multithreaded apartment stays. Called first by the child when a point was asked for; a failure is not fatal and is kept for `com_security`.
/// A debug build does nothing.
pub(super) fn keep_com_security() {
    if cfg!(debug_assertions) {
        return;
    }
    COM_SECURITY.get_or_init(|| {
        let (sender, receiver) = channel();
        let spawned = std::thread::Builder::new()
            .name("com-keeper".into())
            .spawn(move || {
                // SAFETY: plain COM calls on this thread; the descriptor outlives `CoInitializeSecurity` because the thread never ends.
                let init = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
                let sd = com_sd();
                let code = match &sd {
                    Ok(sd) => unsafe {
                        CoInitializeSecurity(
                            sd.pointer(),
                            -1,
                            null(),
                            null(),
                            RPC_C_AUTHN_LEVEL_PKT_PRIVACY,
                            RPC_C_IMP_LEVEL_IDENTIFY,
                            null(),
                            (EOAC_DISABLE_AAA | EOAC_NO_CUSTOM_MARSHAL) as u32,
                            null(),
                        )
                    },
                    Err(code) => *code,
                };
                let _ = sender.send(if code >= 0 && init < 0 { init } else { code });
                loop {
                    std::thread::park();
                }
            });
        if spawned.is_err() {
            -1
        } else {
            receiver.recv().unwrap_or(-1)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetSecurityDescriptorControl,
        OWNER_SECURITY_INFORMATION,
    };

    #[test]
    fn api_structs_match_the_sdk_layout() {
        assert_eq!(std::mem::size_of::<RestorePointInfo>(), 528);
        assert_eq!(std::mem::size_of::<ManagerStatus>(), 12);
    }

    #[test]
    fn failed_begin_is_told_by_its_status() {
        assert_eq!(outcome_of(1058), (PointOutcome::Off, None));
        for code in [112, 1460, 10, 1, 5, 0xC000_0001] {
            assert_eq!(outcome_of(code), (PointOutcome::Failed, Some(code)));
        }
    }

    #[test]
    fn a_new_sequence_number_is_a_created_point() {
        assert_eq!(classify(10, Some(9)), PointOutcome::Created);
        assert_eq!(classify(9, Some(9)), PointOutcome::Skipped);
        assert_eq!(classify(3, Some(9)), PointOutcome::Skipped);
        assert_eq!(
            classify(1, Some(0)),
            PointOutcome::Created,
            "an empty list before"
        );
        assert_eq!(classify(7, None), PointOutcome::Unconfirmed);
    }

    #[test]
    fn descriptions_are_clean_and_fit_the_field() {
        assert_eq!(
            description("Razer\u{0}\n\u{7f} Wizard"),
            "Driver Updater: Razer Wizard"
        );
        let long = description(&"\u{1F600}".repeat(300));
        let units_used: Vec<u16> = long.encode_utf16().collect();
        assert!(units_used.len() <= MAX_UNITS, "{} units", units_used.len());
        assert_eq!(
            String::from_utf16(&units_used).unwrap(),
            long,
            "no lone surrogate"
        );
        let field = units(&long);
        assert_eq!(field[units_used.len()], 0, "NUL terminated");
        assert_eq!(&field[..units_used.len()], &units_used[..]);
        let field = units(&"y".repeat(1000));
        assert_eq!((field[254], field[255]), (u16::from(b'y'), 0));
    }

    #[test]
    fn a_record_round_trips_and_a_later_outcome_is_unknown() {
        let point = RestorePoint {
            outcome: PointOutcome::Failed,
            sequence: Some(7),
            code: Some(112),
            com_code: Some(-2147024891),
        };
        let json = serde_json::to_value(&point).unwrap();
        assert_eq!(json["comCode"], -2147024891);
        assert_eq!(serde_json::from_value::<RestorePoint>(json).unwrap(), point);
        let later: RestorePoint =
            serde_json::from_str(r#"{"outcome":"future","extra":1}"#).unwrap();
        assert_eq!(later.outcome, PointOutcome::Unknown);
        assert!(PointOutcome::Created.proceeds() && !PointOutcome::TimedOut.proceeds());
        assert!(!PointOutcome::Off.proceeds() && !PointOutcome::Unknown.proceeds());
    }

    #[test]
    fn prompts_name_the_reason() {
        let point = |outcome, code| RestorePoint {
            code,
            ..RestorePoint::of(outcome)
        };
        assert_eq!(
            point(PointOutcome::Off, None).reason(),
            "защита системы отключена"
        );
        assert_eq!(
            point(PointOutcome::Failed, Some(5)).reason(),
            "ошибка Windows 5"
        );
        assert_eq!(
            point(PointOutcome::Failed, None).reason(),
            "Windows вернула ошибку"
        );
    }

    #[test]
    fn a_slow_point_times_out_and_a_panic_is_a_failure() {
        let slow = create_with(Duration::from_millis(10), || {
            std::thread::sleep(Duration::from_millis(500));
            RestorePoint::of(PointOutcome::Created)
        });
        assert_eq!(slow.outcome, PointOutcome::TimedOut);
        let panicked = create_with(Duration::from_secs(1), || panic!("test panic"));
        assert_eq!(panicked, RestorePoint::of(PointOutcome::Failed));
        let fast = create_with(Duration::from_secs(1), || {
            RestorePoint::of(PointOutcome::Skipped)
        });
        assert_eq!(fast.outcome, PointOutcome::Skipped);
    }

    #[test]
    fn com_descriptor_is_the_samples_and_absolute() {
        let sd = com_sd().unwrap();
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: `sd.pointer()` is a valid descriptor owned by `sd`; the outputs are plain integers.
        assert_ne!(
            unsafe { GetSecurityDescriptorControl(sd.pointer(), &mut control, &mut revision) },
            0
        );
        assert_eq!(control & 0x8000, 0, "SE_SELF_RELATIVE must be clear");
        let mut text = null_mut();
        // SAFETY: as above; the string is freed after it is copied.
        let back = unsafe {
            assert_ne!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    sd.pointer(),
                    SDDL_REVISION_1,
                    OWNER_SECURITY_INFORMATION
                        | GROUP_SECURITY_INFORMATION
                        | DACL_SECURITY_INFORMATION,
                    &mut text,
                    null_mut(),
                ),
                0
            );
            let length = (0..).take_while(|&index| *text.add(index) != 0).count();
            let value = String::from_utf16(std::slice::from_raw_parts(text, length)).unwrap();
            LocalFree(text.cast());
            value
        };
        // Windows spells the mask 0x1 (COM_RIGHTS_EXECUTE) as CC.
        assert_eq!(back, COM_SDDL.replace("0x1", "CC"));
    }

    /// A debug build never reaches the real API: `create` and `real` refuse before they load or call anything.
    #[cfg(debug_assertions)]
    #[test]
    fn debug_build_never_makes_a_real_point() {
        assert_eq!(create("x"), RestorePoint::of(PointOutcome::Failed));
        assert_eq!(real("x"), RestorePoint::of(PointOutcome::Failed));
        keep_com_security();
        assert!(COM_SECURITY.get().is_none());
    }
}
