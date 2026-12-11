use base64::{Engine as _, engine::general_purpose::STANDARD};
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use p256::pkcs8::DecodePublicKey;
use reqwest::{Url, blocking::Client, redirect::Policy};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject,
};

const REPO: &str = "takeshilp/driver-updater";
const APP: &str = "driver-updater.exe";
const MARKER: &str = "portable-release.flag";
const ACTIVE: &str = "rust-active-version.txt";
const MANIFEST: &str = "updater-win-x64.manifest.json";
const SIGNATURE: &str = "updater-win-x64.manifest.sig";
const FIRST_ATTESTED_VERSION: [u32; 3] = [0, 8, 1];
const READY: &str = "DRIVERUPDATER_READY_EVENT";
const EVENT_PREFIX: &str = r"Local\DriverUpdater.UpdateReady.";
const KEY: &str = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEyb6DnxdBgmhy0kDtPWK/PvgsqskWrl2+mj/eXlFvstQCirdtz47EaAYziF82P2kAjxDMnguGi+7Fb+8qihmEgg==";
const LIMIT: u64 = 256 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
static CHECK: Mutex<()> = Mutex::new(());

pub enum Outcome<T> {
    Current,
    NoRelease,
    Declined,
    Busy,
    UpdatingElsewhere,
    AlreadyInstalled,
    Restart(T),
}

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

#[derive(Deserialize, PartialEq, Eq)]
struct Manifest {
    version: String,
    asset: String,
    sha256: String,
    size: u64,
    #[serde(rename = "payloadSha256")]
    payload_sha256: Option<String>,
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
    if !portable_directory(parent) {
        return None;
    }
    let ancestor = parent
        .parent()
        .filter(|dir| dir.file_name() == Some(OsStr::new("versions")));
    if let Some(versions) = ancestor {
        let root = versions.parent()?;
        // A 0.1.0 (.NET) root that already moved to Rust keeps its launcher; releases no longer ship it, but these installs still exist.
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
    let until = Instant::now() + Duration::from_secs(45);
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
    // The launcher already chose this process, which may be an older verified fallback.
    std::env::var_os(READY).is_none_or(|value| value.is_empty())
        && forward_from(root, env!("CARGO_PKG_VERSION")).is_some()
}

fn active_version(root: &Path) -> Option<(String, [u32; 3])> {
    let marker = root.join(ACTIVE);
    if !safe(&marker, false) {
        return None;
    }
    let mut name = String::new();
    File::open(marker)
        .ok()?
        .take(64)
        .read_to_string(&mut name)
        .ok()?;
    let active = version(&name)?;
    Some((name, active))
}

fn forward_from(root: &Path, current: &str) -> Option<Child> {
    let versions = root.join("versions");
    if !safe(&versions, true) {
        return None;
    }
    let (name, active) = active_version(root)?;
    let current = version(current)?;
    if active <= current {
        return None;
    }
    let target = versions.join(&name);
    if check_attestation(&target, &name).is_ok()
        && let Ok(child) = launch(&target)
    {
        return Some(child);
    }
    let entries = fs::read_dir(versions).ok()?;
    let mut previous: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let candidate = version(&name)?;
            (current < candidate && candidate < active).then(|| (candidate, name, entry.path()))
        })
        .collect();
    previous.sort_unstable_by_key(|(candidate, _, _)| std::cmp::Reverse(*candidate));
    let (_, _, target) = previous
        .into_iter()
        .find(|(_, name, target)| check_attestation(target, name).is_ok())?;
    launch(&target).ok()
}

fn check_attestation(target: &Path, name: &str) -> Result<Manifest> {
    if !portable_directory(target) {
        return Err("Каталог установленной версии недоступен.".into());
    }
    let read = |file: &str, max: u64| -> Result<Vec<u8>> {
        let path = target.join(file);
        if !safe(&path, false) {
            return Err("Отсутствуют сведения о подписи установленного обновления.".into());
        }
        let mut bytes = Vec::new();
        File::open(path)?.take(max + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err("Размер метаданных выпуска превышен.".into());
        }
        Ok(bytes)
    };
    let manifest = verify_manifest(&read(MANIFEST, 8192)?, &read(SIGNATURE, 128)?)?;
    if manifest.version != name || manifest.payload_sha256.is_none() {
        return Err("Манифест установленной версии неполный.".into());
    }
    verify_payload(target, &manifest)?;
    Ok(manifest)
}

fn newer_version<'a>(release: &'a Release, current: &str) -> Result<Option<&'a str>> {
    let name = release
        .tag_name
        .strip_prefix('v')
        .ok_or("Неподдерживаемый тег версии выпуска.")?;
    let next = version(name).ok_or("Неподдерживаемый тег версии выпуска.")?;
    let current = version(current).ok_or("Не удалось определить текущую версию приложения.")?;
    Ok((next > current).then_some(name))
}

fn github_client() -> Result<Client> {
    Ok(Client::builder()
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
        .build()?)
}

fn latest_release(client: &Client) -> Result<Option<Release>> {
    let response = client
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .timeout(Duration::from_secs(20))
        .send()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let release: Release = serde_json::from_reader(response.error_for_status()?.take(1024 * 1024))?;
    Ok((!release.draft && !release.prerelease).then_some(release))
}

struct SignedRelease {
    manifest: Manifest,
    bytes: Vec<u8>,
    signature: Vec<u8>,
}

fn signed_release(client: &Client, release: &Release, new: &str) -> Result<(SignedRelease, Url)> {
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
    let archive_url = asset_url(&archive)?;
    let bytes = read_asset(client, asset_url(MANIFEST)?, 8192)?;
    let signature = read_asset(client, asset_url(SIGNATURE)?, 128)?;
    let manifest = verify_manifest(&bytes, &signature)?;
    if manifest.version != new || manifest.asset != archive {
        return Err("Манифест выпуска неполный.".into());
    }
    Ok((
        SignedRelease {
            manifest,
            bytes,
            signature,
        },
        archive_url,
    ))
}

pub fn check_and_prompt<T>(
    root: &Path,
    acquire: impl FnOnce() -> Option<T>,
    on_approved: impl FnOnce(),
) -> Result<Outcome<T>> {
    let _check = match CHECK.try_lock() {
        Ok(check) => check,
        Err(std::sync::TryLockError::WouldBlock) => return Ok(Outcome::Busy),
        Err(std::sync::TryLockError::Poisoned(_)) => {
            return Err("Проверка обновлений приложения недоступна.".into());
        }
    };
    let client = github_client()?;
    let Some(release) = latest_release(&client)? else {
        return Ok(Outcome::NoRelease);
    };
    let Some(new) = newer_version(&release, env!("CARGO_PKG_VERSION"))? else {
        return Ok(Outcome::Current);
    };
    let Some(update) = UpdateLock::acquire(root)? else {
        return Ok(Outcome::UpdatingElsewhere);
    };
    if update.already_installed(new) {
        return Ok(Outcome::AlreadyInstalled);
    }
    let (signed, archive_url) = signed_release(&client, &release, new)?;
    let expected_digest = archive_digest(&signed.manifest)?;
    let Some(guard) = acquire() else {
        return Ok(Outcome::Busy);
    };
    let response = rfd::MessageDialog::new()
        .set_title("Обновление Driver Updater")
        .set_description(format!(
            "Доступна версия {new}. Установить обновление и перезапустить приложение?"
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show();
    if response != rfd::MessageDialogResult::Yes {
        return Ok(Outcome::Declined);
    }
    on_approved();
    install_release(&update, &signed, expected_digest, || {
        Ok(client.get(archive_url).send()?.error_for_status()?)
    })?;
    Ok(Outcome::Restart(guard))
}

fn archive_digest(manifest: &Manifest) -> Result<[u8; 32]> {
    if version(&manifest.version).is_none() || manifest.size == 0 || manifest.size > LIMIT {
        return Err("Манифест выпуска неполный.".into());
    }
    hex::decode(&manifest.sha256)?
        .try_into()
        .map_err(|_| "Некорректная контрольная сумма архива выпуска.".into())
}

struct UpdateLock<'a> {
    root: &'a Path,
    versions: PathBuf,
    _lock: File,
}

impl<'a> UpdateLock<'a> {
    fn acquire(root: &'a Path) -> Result<Option<Self>> {
        let versions = root.join("versions");
        fs::create_dir_all(&versions)?;
        if !safe(&versions, true) {
            return Err("Каталог версий недоступен.".into());
        }
        let lock_path = versions.join(".update.lock");
        if fs::symlink_metadata(&lock_path).is_ok() && !safe(&lock_path, false) {
            return Err("Недопустимый файл блокировки.".into());
        }
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self {
                root,
                versions,
                _lock: lock,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn already_installed(&self, candidate: &str) -> bool {
        let Some((name, active)) = active_version(self.root) else {
            return false;
        };
        version(candidate).is_some_and(|candidate| active >= candidate)
            && check_attestation(&self.versions.join(&name), &name).is_ok()
    }
}

fn install_release<R: Read>(
    update: &UpdateLock<'_>,
    signed: &SignedRelease,
    expected_digest: [u8; 32],
    open_archive: impl FnOnce() -> Result<R>,
) -> Result<Child> {
    let manifest = &signed.manifest;
    let new = &manifest.version;
    let root = update.root;
    let versions = &update.versions;
    let target = versions.join(new);
    if fs::symlink_metadata(&target).is_ok() && !safe(&target, true) {
        return Err("Каталог версии недоступен.".into());
    }
    if check_attestation(&target, new).is_ok_and(|cached| cached == *manifest) {
        return activate(root, &target, new);
    }
    let scratch = tempfile::tempdir_in(versions)?;
    let input = scratch.path().join("release.zip");
    let mut writer = File::create(&input)?;
    let mut download = open_archive()?.take(manifest.size + 1);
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
    for (name, bytes) in [(MANIFEST, &signed.bytes), (SIGNATURE, &signed.signature)] {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(payload.join(name))?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    verify_payload(&payload, manifest)?;
    let previous = scratch.path().join("previous");
    if safe(&target, true) {
        fs::rename(&target, &previous)?;
    }
    if let Err(error) = fs::rename(payload, &target) {
        if previous.is_dir() {
            restore_previous(scratch, &target, &previous)?;
        }
        return Err(error.into());
    }
    let result = activate(root, &target, new);
    if result.is_err() && previous.is_dir() {
        restore_previous(scratch, &target, &previous)?;
    }
    result
}

fn activate(root: &Path, target: &Path, name: &str) -> Result<Child> {
    let mut child = launch(target)?;
    let result = (|| -> Result<()> {
        let mut marker = tempfile::NamedTempFile::new_in(root)?;
        marker.write_all(name.as_bytes())?;
        marker.as_file().sync_all()?;
        marker.persist(root.join(ACTIVE))?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(child)
}

fn restore_previous(scratch: tempfile::TempDir, target: &Path, previous: &Path) -> Result<()> {
    let restored = (|| -> io::Result<()> {
        if target.is_dir() {
            fs::rename(target, scratch.path().join("failed"))?;
        }
        if previous.is_dir() {
            fs::rename(previous, target)?;
        }
        Ok(())
    })();
    if let Err(error) = restored {
        let saved = scratch.keep();
        return Err(format!(
            "Не удалось вернуть предыдущий каталог ({error}). Резервная папка: {}",
            saved.display()
        )
        .into());
    }
    Ok(())
}

fn verify_payload(root: &Path, manifest: &Manifest) -> Result<()> {
    let Some(expected) = &manifest.payload_sha256 else {
        return if version(&manifest.version) < Some(FIRST_ATTESTED_VERSION) {
            Ok(())
        } else {
            Err("В манифесте нет контрольной суммы файлов обновления.".into())
        };
    };
    if hex::encode(payload_digest(root)?) != expected.to_ascii_lowercase() {
        return Err("Файлы версии не прошли проверку SHA-256.".into());
    }
    Ok(())
}

fn payload_digest(root: &Path) -> Result<[u8; 32]> {
    let mut files = std::collections::BTreeMap::new();
    let mut directories = vec![root.to_owned()];
    let mut total = 0;
    let mut count = 0;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .ok_or("Недопустимый путь версии.")?
                .replace('\\', "/");
            let metadata = fs::symlink_metadata(&path)?;
            count += 1;
            if count > 4096
                || metadata.file_attributes() & 0x400 != 0
                || !relative
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
            {
                return Err("Недопустимые файлы версии.".into());
            }
            if metadata.is_dir() {
                directories.push(path);
            } else if matches!(relative.as_str(), MANIFEST | SIGNATURE) {
                continue;
            } else {
                total += metadata.len().min(512 * 1024 * 1024 + 1);
                if total > 512 * 1024 * 1024 {
                    return Err("Размер файлов версии превышен.".into());
                }
                let mut hash = Sha256::new();
                if io::copy(&mut File::open(path)?.take(metadata.len() + 1), &mut hash)?
                    != metadata.len()
                {
                    return Err("Размер файла версии изменился.".into());
                }
                files.insert(relative, hex::encode(hash.finalize()));
            }
        }
    }
    let mut hash = Sha256::new();
    for (name, digest) in files {
        hash.update(format!("{name}\n{digest}\n"));
    }
    Ok(hash.finalize().into())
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
    if zip.is_empty() || zip.len() > 2048 {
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
    use super::{
        ACTIVE, APP, MANIFEST, MARKER, READY, Release, SIGNATURE, STANDARD, SignedRelease,
        UpdateLock, archive_digest, check_attestation, forward_from, github_client,
        install_release, latest_release, newer_version, portable_directory, signed_release, unpack,
        verify_manifest, verify_payload, version,
    };
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::{self, Read},
        os::windows::process::CommandExt,
        path::{Path, PathBuf},
        process::Command,
        time::{Duration, Instant},
    };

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

    #[test]
    fn only_one_updater_can_hold_the_portable_installation() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let active = UpdateLock::acquire(first.path()).unwrap().unwrap();
        assert!(UpdateLock::acquire(first.path()).unwrap().is_none());
        assert!(UpdateLock::acquire(second.path()).unwrap().is_some());
        drop(active);
        assert!(UpdateLock::acquire(first.path()).unwrap().is_some());
    }

    #[test]
    fn compares_release_versions_numerically_and_rejects_unknown_tags() {
        let mut release = Release {
            tag_name: "v0.10.0".into(),
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        };
        assert_eq!(newer_version(&release, "0.9.9").unwrap(), Some("0.10.0"));
        assert_eq!(newer_version(&release, "0.10.0").unwrap(), None);
        assert_eq!(newer_version(&release, "1.0.0").unwrap(), None);
        release.tag_name = "v0.10.0-preview".into();
        assert!(newer_version(&release, "0.9.9").is_err());
    }

    #[test]
    #[ignore = "requires a signed portable build in DRIVERUPDATER_RELEASE_FIXTURE"]
    fn activates_a_signed_portable_release_only_after_startup() {
        let fixture = PathBuf::from(std::env::var_os("DRIVERUPDATER_RELEASE_FIXTURE").unwrap());
        let bytes = fs::read(fixture.join("updater-win-x64.manifest.json")).unwrap();
        let signature = fs::read(fixture.join("updater-win-x64.manifest.sig")).unwrap();
        let signed = SignedRelease {
            manifest: verify_manifest(&bytes, &signature).unwrap(),
            bytes,
            signature,
        };
        let manifest = &signed.manifest;
        assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
        let archive = fixture.join(&manifest.asset);
        let digest = archive_digest(manifest).unwrap();
        let portable = tempfile::tempdir().unwrap();
        let root = portable.path();
        let active = root.join(ACTIVE);
        let target = root.join("versions").join(&manifest.version);
        fs::write(root.join(MARKER), b"fixture").unwrap();
        fs::write(root.join(APP), b"fixture launcher").unwrap();
        fs::write(&active, "0.0.0").unwrap();
        let update = UpdateLock::acquire(root).unwrap().unwrap();

        let error = install_release(&update, &signed, digest, || {
            let mut input = fs::File::open(&archive)?;
            let mut first = [0];
            input.read_exact(&mut first)?;
            first[0] ^= 1;
            Ok(std::io::Cursor::new(first).chain(input))
        })
        .unwrap_err();
        assert!(error.to_string().contains("SHA-256"));
        assert_eq!(fs::read_to_string(&active).unwrap(), "0.0.0");
        assert!(!target.exists());

        fs::remove_file(&active).unwrap();
        fs::create_dir(&active).unwrap();
        assert!(
            install_release(&update, &signed, digest, || Ok(fs::File::open(&archive)?)).is_err()
        );
        check_attestation(&target, &manifest.version)
            .expect("prepared files survive a failed activation");
        fs::remove_dir(&active).unwrap();
        fs::write(&active, "0.0.0").unwrap();
        assert!(forward_from(root, "0.0.0").is_none());
        let mut child = install_release::<fs::File>(&update, &signed, digest, || {
            panic!("a verified candidate should not be downloaded again")
        })
        .expect("the prepared portable executable signals its readiness");
        let running = child.try_wait();
        let _ = child.kill();
        let _ = child.wait();
        assert!(running.unwrap().is_none());
        assert_eq!(fs::read_to_string(&active).unwrap(), manifest.version);
        assert!(target.join(APP).is_file());
        check_attestation(&target, &manifest.version).unwrap();
        drop(update);
        let update = UpdateLock::acquire(root).unwrap().unwrap();
        assert!(update.already_installed(&manifest.version));
        assert!(update.already_installed("0.8.1"));
        assert!(!update.already_installed("999.0.0"));
        fs::write(target.join(APP), b"corrupted executable").unwrap();
        assert!(check_attestation(&target, &manifest.version).is_err());
        assert!(!update.already_installed(&manifest.version));
        let mut child =
            install_release(&update, &signed, digest, || Ok(fs::File::open(&archive)?)).unwrap();
        let _ = child.kill();
        child.wait().unwrap();
        check_attestation(&target, &manifest.version).unwrap();

        fs::write(&active, "999.0.0").unwrap();
        assert!(forward_from(root, &manifest.version).is_none());
        let mut fallback = forward_from(root, "0.0.0").expect("launch an earlier signed version");
        let running = fallback.try_wait().unwrap().is_none();
        let _ = fallback.kill();
        fallback.wait().unwrap();
        assert!(running);
        assert_eq!(fs::read_to_string(root.join(ACTIVE)).unwrap(), "999.0.0");
    }

    fn signed_fixture(variable: &str) -> (SignedRelease, PathBuf) {
        let directory = PathBuf::from(std::env::var_os(variable).expect(variable));
        let bytes = fs::read(directory.join(MANIFEST)).unwrap();
        let signature = fs::read(directory.join(SIGNATURE)).unwrap();
        let manifest = verify_manifest(&bytes, &signature).unwrap();
        let asset = format!("DriverUpdater-{}-win-x64.zip", manifest.version);
        assert_eq!(manifest.asset, asset);
        (
            SignedRelease {
                manifest,
                bytes,
                signature,
            },
            directory.join(asset),
        )
    }

    fn reopen_original_launcher(root: &Path, target: &Path) {
        let mut launcher = Command::new(root.join(APP))
            .current_dir(root)
            .env_remove(READY)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = launcher.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                launcher.kill().unwrap();
                break launcher.wait().unwrap();
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let stopped = Command::new("powershell.exe")
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .env("DRIVERUPDATER_TEST_TARGET", target.join(APP))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                r#"$ErrorActionPreference = 'Stop'
                   $target = @(Get-CimInstance Win32_Process -Filter "Name = 'driver-updater.exe'" |
                       Where-Object ExecutablePath -EQ $env:DRIVERUPDATER_TEST_TARGET)
                   $target | ForEach-Object {
                       $process = Get-Process -Id $_.ProcessId
                       Stop-Process -InputObject $process
                       if (!$process.WaitForExit(10000)) { exit 1 }
                   }
                   if ($target.Count -ne 1) { exit 1 }"#,
            ])
            .status()
            .unwrap();
        assert!(
            status.success(),
            "original launcher did not forward: {status}"
        );
        assert!(
            stopped.success(),
            "expected one restarted target process: {stopped}"
        );
    }

    fn check_profile_migration(app: &Path, root: &Path, phase: &str) {
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let status = Command::new("node")
            .current_dir(project)
            .arg(project.join("tests/queue-webview.mjs"))
            .arg(app)
            .arg("--profile-migration")
            .arg(root)
            .arg(phase)
            .status()
            .expect("start the WebView profile migration check");
        assert!(
            status.success(),
            "profile migration {phase} failed: {status}"
        );
    }

    #[test]
    #[ignore = "requires two signed portable release fixtures and an interactive Windows session"]
    fn upgrades_a_signed_portable_release_locally() {
        const ROOT: &str = "DRIVERUPDATER_TEST_UPGRADE_ROOT";
        const WORKDIR: &str = "DRIVERUPDATER_RUST_WORKDIR";
        let (signed, archive) = signed_fixture("DRIVERUPDATER_RELEASE_FIXTURE");
        let manifest = &signed.manifest;
        let digest = archive_digest(manifest).unwrap();
        if let Some(root) = std::env::var_os(ROOT) {
            let root = PathBuf::from(root);
            let target = root.join("versions").join(&manifest.version);
            let update = UpdateLock::acquire(&root).unwrap().unwrap();
            let result =
                install_release(&update, &signed, digest, || Ok(fs::File::open(&archive)?));
            if std::env::var_os(WORKDIR).is_some() {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "Новая версия не завершила запуск."
                );
                check_attestation(&target, &manifest.version).unwrap();
            } else {
                let mut child = result.expect("the signed target must signal readiness");
                let running = child.try_wait();
                let _ = child.kill();
                child.wait().unwrap();
                assert!(running.unwrap().is_none());
                drop(update);
                reopen_original_launcher(&root, &target);
            }
            return;
        }

        let (previous, previous_archive) = signed_fixture("DRIVERUPDATER_PREVIOUS_RELEASE_FIXTURE");
        assert!(version(&previous.manifest.version) < version(&manifest.version));
        let mut previous_hash = Sha256::new();
        let previous_digest = archive_digest(&previous.manifest).unwrap();
        let previous_size = io::copy(
            &mut fs::File::open(&previous_archive)
                .unwrap()
                .take(previous.manifest.size + 1),
            &mut previous_hash,
        )
        .unwrap();
        assert_eq!(previous_size, previous.manifest.size);
        assert_eq!(previous_hash.finalize()[..], previous_digest);
        let portable = tempfile::tempdir().unwrap();
        let root = portable.path();
        unpack(&previous_archive, root).unwrap();
        assert!(portable_directory(root));
        verify_payload(root, &previous.manifest).unwrap();
        let launcher = root.join(APP);
        let launcher_hash = Sha256::digest(fs::read(&launcher).unwrap());
        let marker = root.join(MARKER);
        let marker_bytes = fs::read(&marker).unwrap();
        let active = root.join(ACTIVE);
        fs::write(&active, &previous.manifest.version).unwrap();
        fs::create_dir(root.join(".data")).unwrap();
        let sentinel = root.join(".data").join("local-upgrade-sentinel");
        fs::write(&sentinel, b"preserve portable data").unwrap();
        check_profile_migration(&launcher, root, "seed");
        let assert_preserved = |expected: &str| {
            assert_eq!(fs::read_to_string(&active).unwrap(), expected);
            assert_eq!(fs::read(&marker).unwrap(), marker_bytes);
            assert_eq!(Sha256::digest(fs::read(&launcher).unwrap()), launcher_hash);
            assert_eq!(fs::read(&sentinel).unwrap(), b"preserve portable data");
        };

        let target = root.join("versions").join(&manifest.version);
        let mut changed_manifest = signed.bytes.clone();
        changed_manifest.push(b'\n');
        assert!(verify_manifest(&changed_manifest, &signed.signature).is_err());
        assert!(!target.exists());
        assert_preserved(&previous.manifest.version);
        let update = UpdateLock::acquire(root).unwrap().unwrap();
        let error = install_release(&update, &signed, digest, || {
            let mut input = fs::File::open(&archive)?;
            let mut first = [0];
            input.read_exact(&mut first)?;
            first[0] ^= 1;
            Ok(io::Cursor::new(first).chain(input))
        })
        .unwrap_err();
        assert!(error.to_string().contains("SHA-256"));
        assert!(!target.exists());
        assert_preserved(&previous.manifest.version);
        drop(update);

        let run_install = |invalid_workdir: Option<&Path>| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "self_update::tests::upgrades_a_signed_portable_release_locally",
                    "--ignored",
                    "--nocapture",
                ])
                .env(ROOT, root)
                .env_remove(READY)
                .env_remove("NO_PROXY")
                .env("HTTPS_PROXY", "http://127.0.0.1:0");
            if let Some(path) = invalid_workdir {
                command.env(WORKDIR, path);
            } else {
                command.env_remove(WORKDIR);
            }
            assert!(command.status().unwrap().success());
        };
        run_install(Some(&sentinel));
        assert_preserved(&previous.manifest.version);
        run_install(None);
        assert_preserved(&manifest.version);
        assert!(root.join(".data").join("webview").is_dir());
        check_profile_migration(&target.join(APP), root, "verify");
        check_attestation(&target, &manifest.version).unwrap();
    }

    #[test]
    #[ignore = "downloads and launches the public stable GitHub release"]
    fn downloads_and_starts_the_public_stable_release() {
        let client = github_client().unwrap();
        let release = latest_release(&client).unwrap().expect("stable release");
        let next = newer_version(&release, "0.0.0").unwrap().unwrap();
        let (signed, archive_url) = signed_release(&client, &release, next).unwrap();
        let digest = archive_digest(&signed.manifest).unwrap();
        let portable = tempfile::tempdir().unwrap();
        let root = portable.path();
        let update = UpdateLock::acquire(root).unwrap().unwrap();
        let mut child = install_release(&update, &signed, digest, || {
            Ok(client.get(archive_url).send()?.error_for_status()?)
        })
        .unwrap();
        let running = child.try_wait();
        let _ = child.kill();
        let _ = child.wait();
        assert!(running.unwrap().is_none());
        assert_eq!(fs::read_to_string(root.join(ACTIVE)).unwrap(), next);
        println!("Downloaded, verified and started GitHub release v{next}.");
    }
}
