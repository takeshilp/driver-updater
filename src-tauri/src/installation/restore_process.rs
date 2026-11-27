use super::recovery::{PreparedBinding, UpdateBackup};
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
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, WAIT_ABANDONED, WAIT_OBJECT_0};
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
const LIMIT: usize = 16 * 1024;

#[derive(Serialize, Deserialize)]
pub(crate) struct RestoreRequest {
    pub work: PathBuf,
    pub directory: PathBuf,
    pub sha256: String,
    pub instance_id: String,
    pub current_inf: String,
    pub current_version: String,
    pub update: Option<UpdateSource>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct UpdateSource {
    pub path: PathBuf,
    pub fingerprint: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RestoreOutcome {
    Applied,
    Cancelled,
    RestartRequired,
    Failed,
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
            || !local_path(&self.directory)
            || self.instance_id.is_empty()
            || self.instance_id.chars().any(char::is_control)
            || !self.current_inf.to_ascii_lowercase().ends_with(".inf")
            || self.current_inf.chars().any(char::is_control)
            || !digest(&self.sha256)
            || self
                .update
                .as_ref()
                .is_some_and(|update| !local_path(&update.path) || !digest(&update.fingerprint))
            || super::parse_version(&self.current_version).is_none()
        {
            return Err("Некорректный запрос на восстановление драйвера.".into());
        }
        Ok(())
    }

    pub(crate) fn launch(self) -> Result<RestoreOutcome, String> {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        match self.spawn(&exe)? {
            Some(child) => child.wait(),
            None => Ok(RestoreOutcome::Cancelled),
        }
    }

    pub(super) fn spawn(self, exe: &Path) -> Result<Option<RestoreChild>, String> {
        let payload = self.encode()?;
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
            return Err("Не удалось определить рабочую папку процесса восстановления.".into());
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
            return Err(format!(
                "Не удалось запустить запрос UAC (0x{apartment:08X})."
            ));
        }
        let launched = unsafe { ShellExecuteExW(&mut execution) };
        let error = (launched == 0).then(io::Error::last_os_error);
        unsafe { CoUninitialize() };
        if let Some(error) = error {
            if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                return Ok(None);
            }
            return Err(format!(
                "Не удалось запросить права администратора ({error})."
            ));
        }
        if execution.hProcess.is_null() {
            return Err("Windows не вернула процесс восстановления.".into());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(execution.hProcess) };
        Ok(Some(RestoreChild(process)))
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

pub(super) struct RestoreChild(OwnedHandle);

impl RestoreChild {
    #[cfg(test)]
    pub(super) fn id(&self) -> u32 {
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.0.as_raw_handle()) }
    }

    pub(super) fn wait(self) -> Result<RestoreOutcome, String> {
        let process = self.0;
        if unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
            return Err("Не удалось дождаться процесса восстановления.".into());
        }
        let mut code = 0;
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
            return Err("Не удалось получить результат восстановления.".into());
        }
        match code as i32 {
            APPLIED => Ok(RestoreOutcome::Applied),
            DECLINED => Ok(RestoreOutcome::Cancelled),
            RESTART => Ok(RestoreOutcome::RestartRequired),
            FAILED => Ok(RestoreOutcome::Failed),
            code => Err(format!("Процесс восстановления завершился с кодом {code}.")),
        }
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
    let _lock = acquire_lock()?;
    let (prepared, action) = if let Some(update) = &request.update {
        (
            PreparedBinding::prepare_update(
                UpdateBackup {
                    work: &request.work,
                    directory: &request.directory,
                    sha256: &request.sha256,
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
                &request.directory,
                &request.sha256,
                &request.instance_id,
                &request.current_inf,
                &request.current_version,
            )?,
            "Восстановить драйвер",
        )
    };
    let device_name: String = prepared
        .device_name
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(200)
        .collect();
    let prompt = format!(
        "{action} для устройства «{device_name}»?\n\nЭкземпляр: {}\nТекущий драйвер: {} ({})\nВыбранная версия: {}",
        request.instance_id,
        request.current_version,
        request.current_inf,
        prepared.target_version(),
    );
    if show_message(&prompt, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
        return Ok(DECLINED);
    }
    let (_, reboot) = prepared.apply()?;
    Ok(if reboot { RESTART } else { APPLIED })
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
    fn restoration_arguments_preserve_unicode_and_require_local_paths() {
        let mut request = RestoreRequest {
            work: PathBuf::from(r"D:\копии драйверов"),
            directory: PathBuf::from(r"\\?\D:\копии драйверов\backups\backup-example"),
            sha256: "a".repeat(64),
            instance_id: r"SWD\DRIVERENUM\0".into(),
            current_inf: "oem0.inf".into(),
            current_version: "1.2.3.4".into(),
            update: None,
        };
        let payload = request.encode().unwrap();
        assert!(
            payload
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        );
        let decoded = decode(Some(&payload)).unwrap();
        assert_eq!(decoded.directory, request.directory);
        assert_eq!(decoded.work, request.work);
        request.update = Some(UpdateSource {
            path: request.directory.join("update.inf"),
            fingerprint: "b".repeat(64),
        });
        let update = decode(Some(&request.encode().unwrap()))
            .unwrap()
            .update
            .unwrap();
        assert_eq!(update.path, request.update.as_ref().unwrap().path);
        request.update.as_mut().unwrap().fingerprint = "bad".into();
        assert!(request.encode().is_err());
        request.update = None;
        request.directory = PathBuf::from(r"\\server\share\backup");
        assert!(request.encode().is_err());
        request.directory = decoded.directory;
        request.sha256.push('!');
        assert!(request.encode().is_err());
        assert!(decode(Some("not json")).is_err());
    }
}
