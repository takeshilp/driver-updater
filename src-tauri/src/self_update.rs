use base64::{Engine as _, engine::general_purpose::STANDARD};
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use p256::pkcs8::DecodePublicKey;
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject,
};

const REPO: &str = "takeshilp/driver-updater";
const APP: &str = "driver-updater.exe";
const MARKER: &str = "portable-release.flag";
const ACTIVE: &str = "rust-active-version.txt";
const READY: &str = "DRIVERUPDATER_READY_EVENT";
const EVENT_PREFIX: &str = r"Local\DriverUpdater.UpdateReady.";
const KEY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEyb6DnxdBgmhy0kDtPWK/PvgsqskWrl2+mj/eXlFvstQCirdtz47EaAYziF82P2kAjxDMnguGi+7Fb+8qihmEgg==";
const LIMIT: u64 = 256 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    asset: String,
    sha256: String,
    size: u64,
}

fn version(text: &str) -> Option<[u32; 3]> {
    let values: Vec<_> = text
        .split('.')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    let result: [u32; 3] = values.try_into().ok()?;
    (format!("{}.{}.{}", result[0], result[1], result[2]) == text).then_some(result)
}

fn safe(path: &Path, dir: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|info| {
        info.file_attributes() & 0x400 == 0 && if dir { info.is_dir() } else { info.is_file() }
    })
}

fn portable_directory(path: &Path) -> bool {
    safe(path, true) && safe(&path.join(MARKER), false) && safe(&path.join(APP), false)
}

pub fn root() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let parent = executable.parent()?;
    if !portable_directory(parent) || unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() } != 0
    {
        return None;
    }
    let ancestor = parent
        .parent()
        .filter(|dir| dir.file_name() == Some(OsStr::new("versions")));
    if let Some(versions) = ancestor {
        let root = versions.parent()?;
        (safe(versions, true)
            && (portable_directory(root)
                || (safe(root, true)
                    && safe(&root.join(MARKER), false)
                    && safe(&root.join("DriverUpdater.App.exe"), false))))
        .then(|| root.to_owned())
    } else {
        Some(parent.to_owned())
    }
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(Some(0)).collect()
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub fn signal_ready() {
    if let Ok(id) = std::env::var(READY)
        && id.len() == 32
        && id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let name = wide(&format!("{EVENT_PREFIX}{id}"));
        let handle = unsafe { OpenEventW(2, 0, name.as_ptr()) };
        if !handle.is_null() {
            let event = Event(handle);
            unsafe {
                SetEvent(event.0);
            }
        }
    }
}

fn launch(target: &Path) -> Result<Child> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let id = hex::encode(random);
    let name = wide(&format!("{EVENT_PREFIX}{id}"));
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let event = Event(handle);
    let mut child = Command::new(target.join(APP))
        .current_dir(target)
        .env(READY, id)
        .spawn()?;
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until && child.try_wait()?.is_none() {
        if unsafe { WaitForSingleObject(event.0, 100) } == WAIT_OBJECT_0 {
            return Ok(child);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("Новая версия не завершила запуск.".into())
}

pub fn try_forward(root: &Path) -> bool {
    let marker = root.join(ACTIVE);
    let versions = root.join("versions");
    if !safe(&marker, false) || !safe(&versions, true) {
        return false;
    }
    let mut name = String::new();
    if File::open(marker)
        .and_then(|file| file.take(64).read_to_string(&mut name))
        .is_err()
        || version(&name) <= version(env!("CARGO_PKG_VERSION"))
    {
        return false;
    }
    let target = versions.join(name);
    portable_directory(&target) && launch(&target).is_ok()
}

pub fn check_and_prompt(root: &Path) -> Result<bool> {
    let client = Client::builder()
        .user_agent("DriverUpdater")
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(240))
        .redirect(Policy::custom(|attempt| {
            let next = attempt.url();
            if attempt.previous().len() <= 3
                && next.scheme() == "https"
                && next.port().is_none()
                && next.username().is_empty()
                && next.password().is_none()
                && matches!(
                    next.host_str(),
                    Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
                )
            {
                attempt.follow()
            } else {
                attempt.error("Неподдерживаемый адрес перенаправления.")
            }
        }))
        .build()?;
    let response = client
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .timeout(Duration::from_secs(20))
        .send()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(false);
    }
    let release: Release = serde_json::from_reader(response.error_for_status()?.take(1024 * 1024))?;
    let Some(new) = release
        .tag_name
        .strip_prefix('v')
        .filter(|name| version(name).is_some())
    else {
        return Ok(false);
    };
    if release.draft || release.prerelease || version(new) <= version(env!("CARGO_PKG_VERSION")) {
        return Ok(false);
    }
    let asset_url = |name: &str| -> Result<Url> {
        let url = format!(
            "https://github.com/{REPO}/releases/download/{}/{name}",
            release.tag_name
        );
        if !release
            .assets
            .iter()
            .any(|asset| asset.name == name && asset.browser_download_url == url)
        {
            return Err("В выпуске нет ожидаемого файла.".into());
        }
        Ok(Url::parse(&url)?)
    };
    let archive = format!("DriverUpdater-{new}-win-x64.zip");
    let manifest = read_asset(&client, asset_url("updater-win-x64.manifest.json")?, 8192)?;
    let signature = read_asset(&client, asset_url("updater-win-x64.manifest.sig")?, 128)?;
    let manifest = verify_manifest(&manifest, &signature)?;
    let expected_digest = hex::decode(&manifest.sha256)?;
    if manifest.version != new
        || manifest.asset != archive
        || expected_digest.len() != 32
        || manifest.size == 0
        || manifest.size > LIMIT
    {
        return Err("Манифест выпуска неполный.".into());
    }
    let response = rfd::MessageDialog::new()
        .set_title("Обновление Driver Updater")
        .set_description(format!(
            "Доступна версия {new}. Скачать её и перезапустить приложение?"
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    if response != rfd::MessageDialogResult::Yes {
        return Ok(false);
    }

    let versions = root.join("versions");
    fs::create_dir_all(&versions)?;
    if !safe(&versions, true) {
        return Err("Каталог версий недоступен.".into());
    }
    let lock_path = versions.join(".update.lock");
    if lock_path.exists() && !safe(&lock_path, false) {
        return Err("Недопустимый файл блокировки.".into());
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()?;
    let scratch = tempfile::tempdir_in(&versions)?;
    let input = scratch.path().join("release.zip");
    let mut writer = File::create(&input)?;
    let mut download = client
        .get(asset_url(&archive)?)
        .send()?
        .error_for_status()?
        .take(manifest.size + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 65536];
    let mut copied = 0;
    loop {
        let used = download.read(&mut buffer)?;
        if used == 0 {
            break;
        }
        copied += used as u64;
        if copied > manifest.size {
            return Err("Размер архива отличается от манифеста.".into());
        }
        hash.update(&buffer[..used]);
        writer.write_all(&buffer[..used])?;
    }
    writer.sync_all()?;
    drop(writer);
    if copied != manifest.size || hash.finalize()[..] != expected_digest {
        return Err("Архив не прошёл проверку SHA-256.".into());
    }

    let payload =
        fs::create_dir(scratch.path().join("payload")).map(|_| scratch.path().join("payload"))?;
    unpack(&input, &payload)?;
    if !portable_directory(&payload) {
        return Err("В архиве нет файлов переносимой версии.".into());
    }
    let target = versions.join(new);
    if target.exists() {
        if !matches_payload(&payload, &target)? {
            return Err("Каталог новой версии уже существует с другими файлами.".into());
        }
    } else {
        fs::rename(payload, &target)?;
    }
    let mut child = launch(&target)?;
    let result = (|| -> Result<()> {
        let mut marker = tempfile::NamedTempFile::new_in(root)?;
        marker.write_all(new.as_bytes())?;
        marker.as_file().sync_all()?;
        marker.persist(root.join(ACTIVE))?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(true)
}

fn matches_payload(expected: &Path, actual: &Path) -> Result<bool> {
    if !safe(actual, true) {
        return Ok(false);
    }
    let files: Vec<_> = fs::read_dir(expected)?.collect::<io::Result<_>>()?;
    if files.len() != fs::read_dir(actual)?.count() {
        return Ok(false);
    }
    for file in files {
        let current = actual.join(file.file_name());
        if file.file_type()?.is_dir() {
            if !matches_payload(&file.path(), &current)? {
                return Ok(false);
            }
        } else if !safe(&current, false) || fs::read(file.path())? != fs::read(current)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn verify_manifest(manifest: &[u8], signature: &[u8]) -> Result<Manifest> {
    let key = VerifyingKey::from_public_key_der(&STANDARD.decode(KEY)?)?;
    key.verify(manifest, &Signature::from_der(signature)?)?;
    Ok(serde_json::from_slice(manifest)?)
}

fn read_asset(client: &Client, url: Url, max: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    client
        .get(url)
        .timeout(Duration::from_secs(20))
        .send()?
        .error_for_status()?
        .take((max + 1) as u64)
        .read_to_end(&mut body)?;
    if body.len() > max {
        return Err("Размер метаданных выпуска превышен.".into());
    }
    Ok(body)
}

fn unpack(input: &Path, target: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(input)?)?;
    if zip.len() == 0 || zip.len() > 2048 {
        return Err("Некорректное число файлов обновления.".into());
    }
    let mut total = 0u64;
    let mut paths = std::collections::HashSet::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let entry_name = entry.name()?;
        let raw = entry_name.trim_end_matches('/');
        let safe_name = !raw.is_empty()
            && raw.len() <= 240
            && paths.insert(raw.to_ascii_lowercase())
            && raw.split('/').all(|part| {
                let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
                !part.is_empty()
                    && !part.ends_with('.')
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                    && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                    && !(stem.len() == 4
                        && (stem.starts_with("COM") || stem.starts_with("LPT"))
                        && stem.as_bytes()[3].is_ascii_digit())
            });
        if !safe_name || entry.is_symlink() {
            return Err("В архиве обновления встретился небезопасный путь.".into());
        }
        let name = entry
            .enclosed_name()
            .ok_or("Файл выходит за пределы каталога обновления.")?;
        let path = target.join(name);
        if entry.is_dir() {
            fs::create_dir_all(path)?;
            continue;
        }
        total = total
            .checked_add(entry.size())
            .ok_or("Слишком большой архив обновления.")?;
        if total > 512 * 1024 * 1024 {
            return Err("Слишком большой архив обновления.".into());
        }
        fs::create_dir_all(path.parent().ok_or("Некорректный путь обновления.")?)?;
        let mut output = OpenOptions::new().create_new(true).write(true).open(path)?;
        let size = entry.size();
        if io::copy(&mut (&mut entry).take(size + 1), &mut output)? != size {
            return Err("Файл обновления имеет неожиданный размер.".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use super::{STANDARD, verify_manifest, version};

    #[test]
    fn published_manifest_verifies_and_changes_are_rejected() {
        let original = br#"{"version":"0.1.0","asset":"DriverUpdater-0.1.0-win-x64.zip","sha256":"0D70B714D1B37A099FE50A5D228573EE3591A495A6D719B5D1190D1914BB088D","size":63305057}"#;
        let signature = STANDARD.decode("MEYCIQCQ7wSxyDWpSYZCdIvg0Njw0aLqeVbb8862vmRTzZQ8nAIhAMO5YFBty8m/Cvz5t2sh+ANP/XKhhB9fKveyDw9kURNJ").unwrap();
        assert_eq!(
            verify_manifest(original, &signature).unwrap().version,
            "0.1.0"
        );
        let mut changed = original.to_vec();
        changed[12] ^= 1;
        assert!(verify_manifest(&changed, &signature).is_err());
    }

    #[test]
    fn versions_are_canonical_and_numeric() {
        assert!(version("0.10.0") > version("0.2.0"));
        assert_eq!(version("0.02.0"), None);
        assert_eq!(version("../0.2.0"), None);
    }
}
