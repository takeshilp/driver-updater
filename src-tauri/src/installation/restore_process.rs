use super::recovery::{BindingOutcome, PreparedBinding, UpdateBackup};
use super::restore_point::{PointOutcome, RestorePoint};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_DLL_NOT_FOUND, ERROR_FILE_NOT_FOUND,
    ERROR_NO_ASSOCIATION, ERROR_NOT_ENOUGH_MEMORY, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
    ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, SetLastError, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, ReleaseMutex,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO,
    MessageBoxW, SW_SHOWNORMAL,
};
use windows_sys::core::w;

const MODE: &str = "--restore-driver";
const APPLIED: i32 = 0;
const DECLINED: i32 = 20;
const RESTART: i32 = 21;
const FAILED: i32 = 22;
const PARTIAL: i32 = 23;
const UNCHANGED: i32 = 24;
const NO_BACKUP: i32 = 25;
const LIMIT: usize = 16 * 1024;

#[derive(Serialize, Deserialize)]
pub(crate) struct RestoreRequest {
    pub work: PathBuf,
    pub instance_id: String,
    pub current_inf: String,
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_id: Option<String>,
    /// Make a Windows restore point in the elevated child before the change (shown in its confirmation).
    #[serde(default)]
    pub restore_point: bool,
    pub action: DriverRequest,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum DriverRequest {
    Backup {
        directory: PathBuf,
        sha256: String,
        update: Option<UpdateSource>,
    },
    SystemRollback,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct UpdateSource {
    pub path: PathBuf,
    pub fingerprint: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RestoreOutcome {
    Started,
    Applied,
    Cancelled,
    RestartRequired,
    Partial,
    Unchanged,
    NoBackup,
    Failed,
}

#[derive(Debug)]
pub(super) enum RestoreLaunchError {
    NotStarted(String),
    OutcomeUnknown(String),
}

fn local_path(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl RestoreRequest {
    fn validate(&self) -> Result<(), String> {
        if !local_path(&self.work)
            || self.instance_id.is_empty()
            || self.instance_id.chars().any(char::is_control)
            || !self.current_inf.to_ascii_lowercase().ends_with(".inf")
            || self.current_inf.chars().any(char::is_control)
            || super::parse_version(&self.current_version).is_none()
            || self
                .history_id
                .as_deref()
                .is_some_and(|id| !super::history::valid_operation_id(id))
        {
            return Err("Некорректный запрос на восстановление драйвера.".into());
        }
        if let DriverRequest::Backup {
            directory,
            sha256,
            update,
        } = &self.action
            && (!local_path(directory)
                || !digest(sha256)
                || update.as_ref().is_some_and(|update| {
                    !local_path(&update.path) || !digest(&update.fingerprint)
                }))
        {
            return Err("Некорректный запрос на изменение драйвера.".into());
        }
        Ok(())
    }

    pub(super) fn launch(&self) -> Result<RestoreOutcome, RestoreLaunchError> {
        let exe = std::env::current_exe()
            .map_err(|error| RestoreLaunchError::NotStarted(error.to_string()))?;
        match self.spawn(&exe)? {
            Some(child) => child.wait(),
            None => Ok(RestoreOutcome::Cancelled),
        }
    }

    pub(super) fn spawn(&self, exe: &Path) -> Result<Option<RestoreChild>, RestoreLaunchError> {
        let payload = self.encode().map_err(RestoreLaunchError::NotStarted)?;
        let parameters: Vec<u16> = format!("{MODE} {payload}\0").encode_utf16().collect();
        let application: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
        let mut system_dir = [0u16; 260];
        let size = unsafe {
            windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW(
                system_dir.as_mut_ptr(),
                system_dir.len() as u32,
            )
        };
        if size == 0 || size as usize >= system_dir.len() {
            return Err(RestoreLaunchError::NotStarted(
                "Не удалось определить рабочую папку процесса восстановления.".into(),
            ));
        }
        let mut execution = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("runas"),
            lpFile: application.as_ptr(),
            lpParameters: parameters.as_ptr(),
            lpDirectory: system_dir.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };

        let apartment = unsafe {
            CoInitializeEx(
                null_mut(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        if apartment < 0 {
            return Err(RestoreLaunchError::NotStarted(format!(
                "Не удалось запустить запрос UAC (0x{apartment:08X})."
            )));
        }
        let launched = unsafe {
            SetLastError(ERROR_SUCCESS);
            ShellExecuteExW(&mut execution)
        };
        let error = (launched == 0).then(io::Error::last_os_error);
        unsafe { CoUninitialize() };
        let process = shell_process(execution.hProcess, error)?;
        Ok(process.map(|process| RestoreChild(unsafe { OwnedHandle::from_raw_handle(process) })))
    }

    fn encode(&self) -> Result<String, String> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        let payload = URL_SAFE_NO_PAD.encode(bytes);
        if payload.len() > LIMIT {
            return Err("Слишком большой запрос на восстановление.".into());
        }
        Ok(payload)
    }
}

fn shell_process(
    process: HANDLE,
    error: Option<io::Error>,
) -> Result<Option<HANDLE>, RestoreLaunchError> {
    if let Some(error) = error {
        let code = error.raw_os_error().map(|code| code as u32);
        if process.is_null() && code == Some(ERROR_CANCELLED) {
            return Ok(None);
        }
        let diagnostic = format!("Не удалось запросить права администратора ({error}).");
        // Only shell errors that identify a refused or impossible launch are conclusive.
        return Err(match code {
            Some(
                ERROR_ACCESS_DENIED
                | ERROR_DLL_NOT_FOUND
                | ERROR_FILE_NOT_FOUND
                | ERROR_NOT_ENOUGH_MEMORY
                | ERROR_NO_ASSOCIATION
                | ERROR_PATH_NOT_FOUND
                | ERROR_SHARING_VIOLATION,
            ) if process.is_null() => RestoreLaunchError::NotStarted(diagnostic),
            _ => RestoreLaunchError::OutcomeUnknown(diagnostic),
        });
    }
    if process.is_null() || process == INVALID_HANDLE_VALUE {
        return Err(RestoreLaunchError::OutcomeUnknown(
            "Windows не вернула процесс восстановления.".into(),
        ));
    }
    Ok(Some(process))
}

pub(super) struct RestoreChild(OwnedHandle);

impl RestoreChild {
    #[cfg(test)]
    pub(super) fn id(&self) -> u32 {
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.0.as_raw_handle()) }
    }

    pub(super) fn wait(self) -> Result<RestoreOutcome, RestoreLaunchError> {
        let process = self.0;
        if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
            return Err(RestoreLaunchError::OutcomeUnknown(
                "Не удалось дождаться процесса восстановления.".into(),
            ));
        }
        let mut code = 0;
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
            return Err(RestoreLaunchError::OutcomeUnknown(
                "Не удалось получить результат восстановления.".into(),
            ));
        }
        outcome_from_code(code as i32).map_err(RestoreLaunchError::OutcomeUnknown)
    }
}

fn outcome_from_code(code: i32) -> Result<RestoreOutcome, String> {
    match code {
        APPLIED => Ok(RestoreOutcome::Applied),
        DECLINED => Ok(RestoreOutcome::Cancelled),
        RESTART => Ok(RestoreOutcome::RestartRequired),
        FAILED => Ok(RestoreOutcome::Failed),
        PARTIAL => Ok(RestoreOutcome::Partial),
        UNCHANGED => Ok(RestoreOutcome::Unchanged),
        NO_BACKUP => Ok(RestoreOutcome::NoBackup),
        code => Err(format!("Процесс восстановления завершился с кодом {code}.")),
    }
}

pub(crate) fn dispatch() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()?.as_os_str() != MODE {
        return None;
    }
    let payload = args.next();
    if args.next().is_some() {
        return Some(FAILED);
    }
    let result = run(payload);
    Some(match result {
        Ok(code) => code,
        Err(error) => {
            show_message(&error, MB_OK | MB_ICONERROR);
            FAILED
        }
    })
}

fn run(payload: Option<OsString>) -> Result<i32, String> {
    require_elevated()?;
    let request = decode(payload.as_ref().and_then(|value| value.to_str()))?;
    if request.restore_point {
        super::restore_point::keep_com_security();
    }
    let _lock = acquire_lock()?;
    let mut point = None;
    let result = run_request(&request, &mut point);
    let outcome = outcome_from_code(result.as_ref().copied().unwrap_or(FAILED))?;
    let _ = super::history::record_result(&request, outcome, point.as_ref());
    result
}

fn run_request(
    request: &RestoreRequest,
    point: &mut Option<RestorePoint>,
) -> Result<i32, String> {
    let DriverRequest::Backup {
        directory,
        sha256,
        update,
    } = &request.action
    else {
        let snapshot = crate::inventory::scan()?;
        let current = super::current_binding(
            &snapshot,
            &request.instance_id,
            &request.current_inf,
            &request.current_version,
        )?;
        if !confirm(
            request,
            &current.name,
            "Откатить драйвер средствами Windows",
            "Windows сама выберет предыдущий пакет из своего хранилища.",
        ) {
            return Ok(DECLINED);
        }
        if request.restore_point && !make_point(&current.name, point) {
            return Ok(DECLINED);
        }
        return Ok(outcome_code(super::recovery::system_rollback(
            &request.instance_id,
            &request.current_inf,
            &request.current_version,
        )?));
    };
    let (prepared, action) = if let Some(update) = update {
        (
            PreparedBinding::prepare_update(
                UpdateBackup {
                    work: &request.work,
                    directory,
                    sha256,
                },
                &update.path,
                &update.fingerprint,
                &request.instance_id,
                &request.current_inf,
                &request.current_version,
            )?,
            "Установить обновление",
        )
    } else {
        (
            PreparedBinding::prepare_restore(
                &request.work,
                directory,
                sha256,
                &request.instance_id,
                &request.current_inf,
                &request.current_version,
            )?,
            "Восстановить драйвер",
        )
    };
    if !confirm(
        request,
        &prepared.device_name,
        action,
        &format!("Выбранная версия: {}", prepared.target_version()),
    ) {
        return Ok(DECLINED);
    }
    if request.restore_point && !make_point(&prepared.device_name, point) {
        return Ok(DECLINED);
    }
    Ok(outcome_code(prepared.apply()?))
}

/// The device name as shown in a prompt or a restore point description: no control or bidi characters, at most 200 characters.
pub(super) fn plain_name(name: &str) -> String {
    name.chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(200)
        .collect()
}

fn confirm_text(
    request: &RestoreRequest,
    device_name: &str,
    action: &str,
    detail: &str,
) -> String {
    let mut prompt = format!(
        "{action} для устройства «{}»?\n\nЭкземпляр: {}\nТекущий драйвер: {} ({})\n{detail}",
        plain_name(device_name),
        request.instance_id,
        request.current_version,
        request.current_inf,
    );
    if request.restore_point {
        prompt.push_str(
            "\nПеред изменением будет создана точка восстановления Windows (старые точки могут быть удалены).",
        );
    }
    prompt
}

fn confirm(request: &RestoreRequest, device_name: &str, action: &str, detail: &str) -> bool {
    let prompt = confirm_text(request, device_name, action, detail);
    show_message(&prompt, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
}

/// Makes the restore point after the change was confirmed and keeps the record for the journal. False when the change must not go on.
fn make_point(device_name: &str, slot: &mut Option<RestorePoint>) -> bool {
    let point = super::restore_point::create(&super::restore_point::description(device_name));
    let proceed = if point.outcome.proceeds() {
        true
    } else if point.outcome == PointOutcome::TimedOut {
        show_message(
            "Windows всё ещё создаёт точку восстановления. Изменение драйвера отменено, повторите его позже.",
            MB_OK | MB_ICONWARNING,
        );
        false
    } else {
        show_message(
            &format!(
                "Не удалось создать точку восстановления Windows: {}.\n\nПродолжить без точки восстановления?",
                point.reason()
            ),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    };
    *slot = Some(point);
    proceed
}

fn outcome_code(outcome: BindingOutcome) -> i32 {
    match outcome {
        BindingOutcome::Applied => APPLIED,
        BindingOutcome::RestartRequired => RESTART,
        BindingOutcome::Partial => PARTIAL,
        BindingOutcome::Unchanged => UNCHANGED,
        BindingOutcome::NoBackup => NO_BACKUP,
    }
}

fn decode(payload: Option<&str>) -> Result<RestoreRequest, String> {
    let payload = payload
        .filter(|value| value.len() <= LIMIT)
        .ok_or("Отсутствует запрос на восстановление.")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| "Некорректный запрос на восстановление.")?;
    let request: RestoreRequest =
        serde_json::from_slice(&bytes).map_err(|_| "Некорректный запрос на восстановление.")?;
    request.validate()?;
    Ok(request)
}

fn require_elevated() -> Result<(), String> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err("Не удалось проверить права процесса восстановления.".into());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0;
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    } == 0
        || elevation.TokenIsElevated == 0
    {
        return Err("Для восстановления требуются права администратора.".into());
    }
    Ok(())
}

struct RestoreLock(OwnedHandle);

impl Drop for RestoreLock {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

fn acquire_lock() -> Result<RestoreLock, String> {
    let handle = unsafe { CreateMutexW(null(), 0, w!("Global\\DriverUpdater.Restore")) };
    if handle.is_null() {
        return Err("Не удалось заблокировать параллельное восстановление.".into());
    }
    let mutex = unsafe { OwnedHandle::from_raw_handle(handle) };
    let state = unsafe { WaitForSingleObject(mutex.as_raw_handle(), 0) };
    if !matches!(state, WAIT_OBJECT_0 | WAIT_ABANDONED) {
        return Err("Другое восстановление уже выполняется.".into());
    }
    Ok(RestoreLock(mutex))
}

fn show_message(message: &str, flags: u32) -> i32 {
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            w!("Изменение драйвера"),
            flags | MB_SETFOREGROUND,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_result_distinguishes_launch_rejection_from_an_untracked_process() {
        use windows_sys::Win32::Foundation::ERROR_DDE_FAIL;

        let error = |code: u32| Some(io::Error::from_raw_os_error(code as i32));
        assert!(
            shell_process(null_mut(), error(ERROR_CANCELLED))
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            shell_process(null_mut(), error(ERROR_FILE_NOT_FOUND)),
            Err(RestoreLaunchError::NotStarted(_))
        ));
        for result in [
            shell_process(null_mut(), error(ERROR_DDE_FAIL)),
            shell_process(null_mut(), error(0)),
            shell_process(null_mut(), None),
            shell_process(INVALID_HANDLE_VALUE, None),
        ] {
            assert!(matches!(result, Err(RestoreLaunchError::OutcomeUnknown(_))));
        }
    }

    #[test]
    fn failed_wait_does_not_confirm_a_launch_failure() {
        use windows_sys::Win32::Foundation::WAIT_FAILED;
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, GetCurrentProcessId()) };
        assert!(!handle.is_null());
        let child = RestoreChild(unsafe { OwnedHandle::from_raw_handle(handle) });
        assert_eq!(unsafe { WaitForSingleObject(handle, 0) }, WAIT_FAILED);
        assert!(matches!(
            child.wait(),
            Err(RestoreLaunchError::OutcomeUnknown(_))
        ));
    }

    #[test]
    fn restoration_arguments_preserve_unicode_and_require_local_paths() {
        let work = PathBuf::from(r"D:\копии драйверов");
        let directory = PathBuf::from(r"\\?\D:\копии драйверов\backups\backup-example");
        let mut request = RestoreRequest {
            history_id: None,
            restore_point: true,
            work: work.clone(),
            instance_id: r"SWD\DRIVERENUM\0".into(),
            current_inf: "oem0.inf".into(),
            current_version: "1.2.3.4".into(),
            action: DriverRequest::Backup {
                directory: directory.clone(),
                sha256: "a".repeat(64),
                update: Some(UpdateSource {
                    path: directory.join("update.inf"),
                    fingerprint: "b".repeat(64),
                }),
            },
        };
        let payload = request.encode().unwrap();
        assert!(
            payload
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        );
        let decoded = decode(Some(&payload)).unwrap();
        assert!(decoded.restore_point);
        assert_eq!(decoded.work, work);
        let DriverRequest::Backup {
            directory: saved,
            update,
            ..
        } = decoded.action
        else {
            panic!("Backup action changed")
        };
        assert_eq!(saved, directory);
        assert_eq!(update.unwrap().path, directory.join("update.inf"));

        let DriverRequest::Backup { directory, .. } = &mut request.action else {
            unreachable!()
        };
        *directory = PathBuf::from(r"\\server\share\backup");
        assert!(request.encode().is_err());
        request.action = DriverRequest::SystemRollback;
        assert!(decode(Some(&request.encode().unwrap())).is_ok());
        assert!(decode(Some("not json")).is_err());
    }

    #[test]
    fn request_without_the_point_field_decodes_as_off() {
        let json = serde_json::json!({
            "work": r"D:\work", "instance_id": r"ROOT\FIXTURE", "current_inf": "oem1.inf",
            "current_version": "1.0.0.0", "action": { "kind": "system_rollback" }
        });
        let payload = URL_SAFE_NO_PAD.encode(json.to_string());
        assert!(!decode(Some(&payload)).unwrap().restore_point);
    }

    #[test]
    fn the_confirmation_names_the_point_only_when_it_is_asked_for() {
        let mut request = RestoreRequest {
            history_id: None,
            restore_point: false,
            work: PathBuf::from(r"D:\work"),
            instance_id: r"ROOT\FIXTURE".into(),
            current_inf: "oem1.inf".into(),
            current_version: "1.0.0.0".into(),
            action: DriverRequest::SystemRollback,
        };
        let without = confirm_text(&request, "Dev\u{202e}ice\n", "Откатить", "Детали");
        assert!(!without.contains("точка восстановления"));
        assert!(without.contains("«Device»") && without.contains("Детали"));
        request.restore_point = true;
        let with = confirm_text(&request, "Device", "Откатить", "Детали");
        assert!(with.contains("Перед изменением будет создана точка восстановления Windows"));
        assert!(with.contains("старые точки могут быть удалены"));
    }
}
