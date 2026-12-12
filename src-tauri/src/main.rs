#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalog;
mod device_profile;
mod installation;
mod inventory;
mod packages;
mod self_update;
mod update_cache;
mod update_rules;
mod updates;

use std::{
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

struct AppState {
    view: Arc<Mutex<CheckedView>>,
    work: PathBuf,
    portable_root: Option<PathBuf>,
    update_cancel: Mutex<Option<ActiveSearch>>,
    package_cancel: Mutex<Option<ActivePackage>>,
    backup_cancel: Mutex<Option<Arc<AtomicBool>>>,
    staged_offline_set: Arc<Mutex<Option<OfflineSet>>>,
    opened_offline_set: Arc<Mutex<Option<OfflineSet>>>,
    change_in_progress: Arc<AtomicBool>,
}

#[derive(Clone)]
struct OfflineSet {
    directory: Arc<tempfile::TempDir>,
    entries: Vec<OfflineDriver>,
}

#[derive(Clone)]
struct OfflineDriver {
    name: String,
    path: PathBuf,
    fingerprint: Option<String>,
}

impl OfflineSet {
    fn new(prefix: &str) -> AppResult<Self> {
        let directory = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            directory: Arc::new(directory),
            entries: Vec::new(),
        })
    }

    fn names(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect()
    }

    fn fingerprint_for_staging(&self, driver: &packages::DriverReport) -> AppResult<String> {
        // The portable bundle's only INF is included in the fingerprint.
        let fingerprint = installation::package_fingerprint(driver)?;
        if self
            .entries
            .iter()
            .any(|entry| entry.fingerprint.as_deref() == Some(fingerprint.as_str()))
        {
            return Err("Этот драйвер уже добавлен в офлайн-набор.".into());
        }
        Ok(fingerprint)
    }

    fn remove(&mut self, index: usize) -> AppResult<Vec<String>> {
        let entry = self
            .entries
            .get(index)
            .ok_or("Пакет больше не входит в набор.")?;
        if Arc::strong_count(&self.directory) != 1 {
            return Err("Дождитесь завершения сохранения офлайн-набора.".into());
        }
        std::fs::remove_file(&entry.path).map_err(|error| error.to_string())?;
        self.entries.remove(index);
        Ok(self.names())
    }
}

#[test]
fn offline_set_rejects_reinspected_driver_until_removed() {
    let report = |inf_path: &str, catalog_hash: &str| packages::DriverReport {
        inf_path: inf_path.into(),
        catalog_name: Some("fixture.cat".into()),
        driver_version: None,
        driver_provider: None,
        class_guid: None,
        files_verified: true,
        verified_files: 1,
        file_count: 1,
        issues: Vec::new(),
        files: vec![
            packages::FileEvidence {
                path: inf_path.rsplit('/').next().unwrap().into(),
                sha256: "ab".repeat(32),
            },
            packages::FileEvidence {
                path: "fixture.cat".into(),
                sha256: catalog_hash.repeat(32),
            },
        ],
        candidates: Vec::new(),
    };
    let driver = report("fixture.inf", "cd");
    let mut reinspected = report("driver/fixture.inf", "CD");
    reinspected.files.reverse();

    let mut set = OfflineSet::new("offline-stage-test-").unwrap();
    let fingerprint = set.fingerprint_for_staging(&driver).unwrap();
    let path = set.directory.path().join("fixture.zip");
    std::fs::write(&path, b"staged driver").unwrap();
    set.entries.push(OfflineDriver {
        name: "fixture.inf".into(),
        path: path.clone(),
        fingerprint: Some(fingerprint.clone()),
    });

    for duplicate in [&driver, &reinspected] {
        assert_eq!(
            set.fingerprint_for_staging(duplicate).unwrap_err(),
            "Этот драйвер уже добавлен в офлайн-набор."
        );
    }
    for distinct in [report("fixture.inf", "ef"), report("another.inf", "cd")] {
        assert_ne!(set.fingerprint_for_staging(&distinct).unwrap(), fingerprint);
    }
    assert!(set.remove(0).unwrap().is_empty());
    assert!(!path.exists());
    assert_eq!(
        set.fingerprint_for_staging(&reinspected).unwrap(),
        fingerprint
    );
}

type SearchResult = AppResult<Arc<updates::WindowsUpdateResult>>;

struct ActiveSearch {
    token: Arc<AtomicBool>,
    result: tauri::async_runtime::Sender<SearchResult>,
}

impl ActiveSearch {
    fn cancel(&self) {
        self.token.store(true, Ordering::Release);
        let _ = self
            .result
            .try_send(Err("Поиск обновлений отменён.".into()));
    }
}

#[test]
fn search_cancel_answers_before_native_cleanup() {
    let token = Arc::new(AtomicBool::new(false));
    let (result, mut receive) = tauri::async_runtime::channel(1);
    let search = ActiveSearch {
        token: token.clone(),
        result,
    };
    search.cancel();
    assert!(matches!(receive.try_recv(), Ok(Err(_))));
    assert!(token.load(Ordering::Acquire));
}

struct ChangeGuard(Arc<AtomicBool>);

impl ChangeGuard {
    fn acquire(active: &Arc<AtomicBool>) -> Option<Self> {
        active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(active.clone()))
    }
}

impl Drop for ChangeGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Default)]
struct CheckedView {
    snapshot: Option<Arc<inventory::InventorySnapshot>>,
    package: Option<Arc<packages::PackageReport>>,
    updates: Option<Arc<updates::WindowsUpdateResult>>,
    queue_plan: Option<QueuePlan>,
}

struct QueuePlan {
    id: String,
    snapshot: Option<Arc<inventory::InventorySnapshot>>,
}

type AppResult<T> = Result<T, String>;

const STALE_INSPECTION: &str = "Результат проверки пакета изменился. Проверьте пакет повторно.";
const STALE_QUEUE_PLAN: &str = "План очереди устарел. Рассчитайте его повторно.";

impl CheckedView {
    fn queue_plan_snapshot(&self, plan_id: &str) -> AppResult<&Arc<inventory::InventorySnapshot>> {
        self.queue_plan
            .as_ref()
            .filter(|plan| plan.id == plan_id)
            .and_then(|plan| plan.snapshot.as_ref())
            .ok_or_else(|| STALE_QUEUE_PLAN.into())
    }

    fn take_queue_plan(&mut self, plan_id: &str) -> Option<QueuePlan> {
        if self
            .queue_plan
            .as_ref()
            .is_some_and(|plan| plan.id == plan_id)
        {
            self.queue_plan.take()
        } else {
            None
        }
    }

    fn finish_queue_plan(
        &mut self,
        plan_id: &str,
        snapshot: AppResult<inventory::InventorySnapshot>,
    ) -> AppResult<()> {
        let mut plan = self.take_queue_plan(plan_id).ok_or(STALE_QUEUE_PLAN)?;
        plan.snapshot = Some(Arc::new(snapshot?));
        self.queue_plan = Some(plan);
        Ok(())
    }

    fn inspected_package(&self, inspection_id: &str) -> AppResult<Arc<packages::PackageReport>> {
        self.package
            .as_ref()
            .filter(|report| report.inspection_id == inspection_id)
            .cloned()
            .ok_or_else(|| STALE_INSPECTION.into())
    }

    fn require_current_inspection(&self, package: &Arc<packages::PackageReport>) -> AppResult<()> {
        if self
            .package
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, package))
        {
            Ok(())
        } else {
            Err(STALE_INSPECTION.into())
        }
    }
}

#[cfg(test)]
fn empty_inventory() -> inventory::InventorySnapshot {
    inventory::InventorySnapshot {
        computer: inventory::ComputerProfile {
            manufacturer: None,
            model: None,
            system_sku: None,
            windows_version: "10.0.26100".into(),
            architecture: "x64".into(),
        },
        devices: Vec::new(),
        captured_at: time::OffsetDateTime::UNIX_EPOCH,
    }
}

#[test]
fn queue_plan_rejects_stale_results_and_close_requests() {
    let active = |id: &str| QueuePlan {
        id: id.into(),
        snapshot: None,
    };
    let mut view = CheckedView {
        snapshot: Some(Arc::new(empty_inventory())),
        queue_plan: Some(active("first")),
        ..Default::default()
    };
    assert!(matches!(view.queue_plan_snapshot("first"), Err(error) if error == STALE_QUEUE_PLAN));
    view.queue_plan = Some(active("second"));
    assert_eq!(
        view.finish_queue_plan("first", Ok(empty_inventory())),
        Err(STALE_QUEUE_PLAN.into())
    );
    assert!(view.take_queue_plan("first").is_none());
    view.finish_queue_plan("second", Ok(empty_inventory()))
        .unwrap();
    assert!(view.queue_plan_snapshot("second").is_ok());
    assert!(view.queue_plan_snapshot("first").is_err());

    view = CheckedView {
        snapshot: Some(Arc::new(empty_inventory())),
        ..Default::default()
    };
    assert!(view.queue_plan_snapshot("second").is_err());
    assert!(
        view.finish_queue_plan("second", Ok(empty_inventory()))
            .is_err()
    );
}

#[test]
fn reinspection_rejects_stale_identity_even_with_the_same_inf_sha256() {
    let snapshot = empty_inventory();
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("fixture.inf");
    std::fs::write(&path, "[Version]\nSignature=\"$Windows NT$\"\n").unwrap();
    let inspect = || Arc::new(packages::inspect(&path, work.path(), &snapshot).unwrap());
    let first = inspect();
    let second = inspect();
    assert_eq!(first.sha256, second.sha256);
    assert!(!first.inspection_id.is_empty() && !second.inspection_id.is_empty());
    assert_ne!(first.inspection_id, second.inspection_id);

    let mut view = CheckedView {
        package: Some(first.clone()),
        ..Default::default()
    };
    let accepted = view.inspected_package(&first.inspection_id).unwrap();
    assert!(Arc::ptr_eq(&accepted, &first));
    view.package = Some(second.clone());
    assert_eq!(
        view.inspected_package(&first.inspection_id).unwrap_err(),
        STALE_INSPECTION
    );
    assert_eq!(
        view.require_current_inspection(&accepted).unwrap_err(),
        STALE_INSPECTION
    );
    assert!(Arc::ptr_eq(
        &view.inspected_package(&second.inspection_id).unwrap(),
        &second
    ));
}

impl AppState {
    fn snapshot(&self) -> AppResult<Arc<inventory::InventorySnapshot>> {
        lock(&self.view)?
            .snapshot
            .clone()
            .ok_or_else(|| "Сначала просканируйте устройства.".into())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> AppResult<std::sync::MutexGuard<'_, T>> {
    mutex.lock().map_err(|error| error.to_string())
}

async fn blocking<T: Send + 'static>(
    action: impl FnOnce() -> AppResult<T> + Send + 'static,
) -> AppResult<T> {
    tauri::async_runtime::spawn_blocking(action)
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn scan_inventory(
    state: State<'_, AppState>,
) -> AppResult<Arc<inventory::InventorySnapshot>> {
    lock(&state.view)?.queue_plan = None;
    cancel_search(state.clone())?;
    cancel_package(state.clone())?;
    let snapshot = Arc::new(blocking(inventory::scan).await?);
    {
        let active = lock(&state.package_cancel)?;
        *lock(&state.view)? = CheckedView {
            snapshot: Some(snapshot.clone()),
            ..Default::default()
        };
        if let Some(package) = active.as_ref() {
            package.cancel();
        }
    }
    let history_snapshot = snapshot.clone();
    let work = state.work.clone();
    tauri::async_runtime::spawn_blocking(move || {
        installation::history::reconcile_all(&work, &history_snapshot)
    });
    Ok(snapshot)
}

#[tauri::command]
async fn save_report(state: State<'_, AppState>) -> AppResult<Option<String>> {
    let (snapshot, package, updates) = {
        let view = lock(&state.view)?;
        let snapshot = view
            .snapshot
            .clone()
            .ok_or("Сначала просканируйте устройства.")?;
        (snapshot, view.package.clone(), view.updates.clone())
    };
    let work = state.work.clone();
    blocking(move || {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Отчёт JSON", &["json"])
            .set_file_name("driver-inventory.json")
            .save_file()
        else {
            return Ok(None);
        };

        inventory::save_report(
            &snapshot,
            &path,
            &work,
            package.as_deref(),
            updates.as_deref(),
        )?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
}

#[tauri::command]
async fn search_updates(app: tauri::AppHandle, state: State<'_, AppState>) -> SearchResult {
    let snapshot = state.snapshot()?;
    let token = Arc::new(AtomicBool::new(false));
    let (result, mut receive) = tauri::async_runtime::channel(1);
    {
        let mut active = lock(&state.update_cancel)?;
        if active.is_some() {
            return Err("Windows Update ещё выполняет или завершает предыдущий поиск.".into());
        }
        *active = Some(ActiveSearch {
            token: token.clone(),
            result,
        });
    }
    let _ = app.emit("update-search-started", ());
    let worker_token = token.clone();
    let work = state.work.clone();
    tauri::async_runtime::spawn(async move {
        let checked_snapshot = snapshot.clone();
        let cancelled = worker_token.clone();
        let found = blocking(move || {
            let result = updates::search_cancellable(&snapshot, &cancelled)?;
            // Best effort: the cache only fills the list at the next start, so a failed write must not fail the search.
            let _ = update_cache::save(&work, &snapshot, &result);
            Ok(result)
        })
        .await;
        let state = app.state::<AppState>();
        let mut active = state
            .update_cancel
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(search) = active.take()
            && !worker_token.load(Ordering::Acquire)
        {
            let result = found.and_then(|result| {
                let mut view = lock(&state.view)?;
                if !view
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &checked_snapshot))
                {
                    return Err("Список устройств изменился. Запустите поиск повторно.".into());
                }
                let result = Arc::new(result);
                view.updates = Some(result.clone());
                Ok(result)
            });
            let _ = search.result.try_send(result);
        }
    });
    match tokio::time::timeout(updates::SEARCH_TIMEOUT, receive.recv()).await {
        Ok(Some(result)) => result,
        Ok(None) => Err("Поиск Windows Update завершился без результата.".into()),
        Err(_) => {
            token.store(true, Ordering::Release);
            Err("Истекло время ожидания Windows Update.".into())
        }
    }
}

#[tauri::command]
async fn cached_updates(
    state: State<'_, AppState>,
) -> AppResult<Option<update_cache::UpdateCache>> {
    let snapshot = state.snapshot()?;
    let work = state.work.clone();
    blocking(move || Ok(update_cache::load(&work, &snapshot))).await
}

#[tauri::command]
fn cancel_search(state: State<'_, AppState>) -> AppResult<bool> {
    if let Some(search) = lock(&state.update_cancel)?.as_ref() {
        search.cancel();
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
fn open_catalog(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    instance_id: String,
    query: Option<String>,
) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let snapshot = state.snapshot()?;
    let device = snapshot
        .devices
        .iter()
        .find(|device| device.instance_id.eq_ignore_ascii_case(&instance_id))
        .ok_or("Устройство не найдено. Просканируйте устройства повторно.")?;
    let id = match query {
        Some(query) => catalog::checked_query(device, &query)?,
        // The most specific id with a vendor and a device, else today's first hardware id (a device the app does not search itself).
        None => catalog::queries(device)
            .into_iter()
            .next()
            .or_else(|| device.hardware_ids.first().cloned())
            .ok_or("У устройства нет аппаратного идентификатора.")?,
    };
    app.opener()
        .open_url(catalog::search_url(&id)?, None::<&str>)
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn search_catalog(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<catalog::CatalogSearch> {
    let snapshot = state.snapshot()?;
    blocking(move || {
        let device = snapshot
            .devices
            .iter()
            .find(|device| device.instance_id.eq_ignore_ascii_case(&instance_id))
            .ok_or("Устройство не найдено. Просканируйте устройства повторно.")?;
        catalog::search(device)
    })
    .await
}

#[tauri::command]
async fn catalog_download_url(update_id: String) -> AppResult<String> {
    blocking(move || catalog::download_url(&update_id)).await
}

#[tauri::command]
async fn export_device_profile(state: State<'_, AppState>, instance_id: String) -> AppResult<bool> {
    let snapshot = state.snapshot()?;
    blocking(move || {
        let Some(destination) = rfd::FileDialog::new()
            .add_filter("Профиль устройства JSON", &["json"])
            .set_file_name("device-profile.json")
            .save_file()
        else {
            return Ok(false);
        };
        device_profile::save(&snapshot, &instance_id, &destination)?;
        Ok(true)
    })
    .await
}

#[tauri::command]
async fn open_device_profile_catalog(app: tauri::AppHandle) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let id = blocking(move || {
        let Some(profile) = rfd::FileDialog::new()
            .add_filter("Профиль устройства JSON", &["json"])
            .pick_file()
        else {
            return Ok(None);
        };
        device_profile::read_catalog_id(&profile).map(Some)
    })
    .await?;
    if let Some(id) = id {
        app.opener()
            .open_url(catalog::search_url(&id)?, None::<&str>)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn find_update<'a>(view: &'a CheckedView, key: &str) -> AppResult<&'a updates::DriverCandidate> {
    view.updates
        .as_ref()
        .and_then(|result| {
            result
                .candidates
                .iter()
                .find(|candidate| candidate.key.as_deref() == Some(key))
        })
        .ok_or_else(|| "Запустите поиск Windows Update повторно.".into())
}

#[tauri::command]
async fn list_update_rules(state: State<'_, AppState>) -> AppResult<Vec<update_rules::UpdateRule>> {
    let work = state.work.clone();
    blocking(move || update_rules::list(&work)).await
}

#[tauri::command]
async fn set_update_rule(
    state: State<'_, AppState>,
    key: String,
    action: update_rules::RuleAction,
) -> AppResult<update_rules::UpdateRule> {
    let title = {
        let view = lock(&state.view)?;
        find_update(&view, &key)?.title.clone()
    };
    let work = state.work.clone();
    blocking(move || update_rules::set(&work, key, title, action)).await
}

#[tauri::command]
async fn clear_update_rule(state: State<'_, AppState>, key: String) -> AppResult<()> {
    let work = state.work.clone();
    blocking(move || update_rules::clear(&work, &key)).await
}

#[tauri::command]
fn open_update_catalog(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key: String,
) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let view = lock(&state.view)?;
    let id = find_update(&view, &key)?
        .update_id
        .as_deref()
        .ok_or("Идентификатор обновления не найден.")?;
    let mut url =
        reqwest::Url::parse("https://www.catalog.update.microsoft.com/ScopedViewInline.aspx")
            .map_err(|error| error.to_string())?;
    url.query_pairs_mut().append_pair("updateid", id);
    drop(view);
    app.opener()
        .open_url(url.to_string(), None::<&str>)
        .map_err(|error| error.to_string())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateDownload {
    key: String,
    package_key: String,
    index: usize,
    instance_id: Option<String>,
}

type PackageResult = AppResult<Option<Arc<packages::PackageReport>>>;

struct ActivePackage {
    token: Arc<AtomicBool>,
    result: tauri::async_runtime::Sender<PackageResult>,
}

impl ActivePackage {
    fn cancel(&self) {
        self.token.store(true, Ordering::Release);
        let _ = self
            .result
            .try_send(Err("Проверка пакета отменена.".into()));
    }

    fn busy_message(&self) -> &'static str {
        if self.token.load(Ordering::Acquire) {
            "Завершается предыдущая проверка пакета. Повторите попытку."
        } else {
            "Проверка пакета уже выполняется."
        }
    }
}

#[test]
fn package_cancel_answers_before_native_cleanup() {
    let token = Arc::new(AtomicBool::new(false));
    let (result, mut receive) = tauri::async_runtime::channel(1);
    let package = ActivePackage {
        token: token.clone(),
        result,
    };
    assert_eq!(package.busy_message(), "Проверка пакета уже выполняется.");
    package.cancel();
    assert_eq!(
        receive.try_recv().unwrap().unwrap_err(),
        "Проверка пакета отменена."
    );
    assert!(token.load(Ordering::Acquire));
    assert_eq!(
        package.busy_message(),
        "Завершается предыдущая проверка пакета. Повторите попытку."
    );
}

#[tauri::command]
fn cancel_package(state: State<'_, AppState>) -> AppResult<bool> {
    if let Some(package) = lock(&state.package_cancel)?.as_ref() {
        package.cancel();
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
async fn inspect_package(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    request_id: NonZeroU64,
    on_progress: tauri::ipc::Channel<PackageProgress>,
    url: Option<String>,
    update: Option<UpdateDownload>,
    offline_index: Option<usize>,
) -> PackageResult {
    if (update.is_some() && url.is_some())
        || (offline_index.is_some() && (update.is_some() || url.is_some()))
    {
        return Err("Выберите один источник пакета.".into());
    }
    let token = Arc::new(AtomicBool::new(false));
    let (result, mut receive) = tauri::async_runtime::channel(1);
    let (snapshot, linked, offline) = {
        let mut active = lock(&state.package_cancel)?;
        if let Some(package) = active.as_ref() {
            return Err(package.busy_message().into());
        }
        let view = lock(&state.view)?;
        let snapshot = view
            .snapshot
            .clone()
            .ok_or("Сначала просканируйте устройства.")?;
        let linked = update
            .map(|selection| -> AppResult<_> {
                let candidate = find_update(&view, &selection.key)?;
                let package = candidate
                    .packages
                    .get(selection.index)
                    .filter(|package| package.package_key == selection.package_key)
                    .ok_or("Файл пакета изменился. Выберите его повторно.")?;
                let targets: std::collections::HashSet<_> = candidate
                    .matches
                    .iter()
                    .map(|target| target.instance_id.to_ascii_uppercase())
                    .collect();
                let targets = restrict_update_targets(targets, selection.instance_id.as_deref())?;
                Ok((package.url.clone(), targets, selection.key))
            })
            .transpose()?;
        let offline = offline_index
            .map(|index| -> AppResult<_> {
                let opened = lock(&state.opened_offline_set)?;
                let set = opened.as_ref().ok_or("Сначала откройте офлайн-набор.")?;
                let entry = set
                    .entries
                    .get(index)
                    .ok_or("Файл офлайн-набора недоступен. Выберите его повторно.")?;
                Ok((entry.path.clone(), set.directory.clone()))
            })
            .transpose()?;
        *active = Some(ActivePackage {
            token: token.clone(),
            result,
        });
        (snapshot, linked, offline)
    };
    let work = state.work.join("packages");
    if linked.is_some() || url.is_some() {
        let _ = app.emit("package-inspection-started", ());
    }
    let checked_snapshot = snapshot.clone();
    let checked_offline = offline.as_ref().map(|(_, directory)| directory.clone());
    let worker_app = app.clone();
    let worker = blocking(move || {
        if token.load(Ordering::Acquire) {
            return Ok(None);
        }
        let progress = |progress| {
            if !token.load(Ordering::Acquire) {
                let _ = on_progress.send(PackageProgress {
                    request_id,
                    progress,
                });
            }
        };
        if let Some((url, targets, key)) = linked {
            if update_rules::is_hidden(work.parent().ok_or("Папка приложения недоступна.")?, &key)?
            {
                return Err("Сначала верните обновление из скрытых.".into());
            }
            let mut package = packages::download_and_inspect_cancellable(
                url.as_str(),
                &work,
                &snapshot,
                &token,
                progress,
            )?;
            for driver in &mut package.drivers {
                driver
                    .candidates
                    .retain(|match_| targets.contains(&match_.instance_id.to_ascii_uppercase()));
            }
            package.drivers.sort_by_key(|driver| {
                let exact = driver
                    .candidates
                    .iter()
                    .any(|match_| match_.match_kind == "hardware");
                (
                    !exact || !driver.files_verified || !driver.issues.is_empty(),
                    !exact,
                    driver.candidates.is_empty(),
                )
            });
            package.update_key = Some(key);
            return Ok(Some(package));
        }
        if let Some(url) = url {
            return packages::download_and_inspect_cancellable(
                &url, &work, &snapshot, &token, progress,
            )
            .map(Some);
        }

        let path = if let Some((path, _)) = &offline {
            Some(path.clone())
        } else {
            rfd::FileDialog::new()
                .add_filter("Пакеты драйверов", &["inf", "zip", "cab"])
                .pick_file()
        };
        let Some(path) = path else {
            return Ok(None);
        };
        if token.load(Ordering::Acquire) {
            return Ok(None);
        }
        let _ = worker_app.emit("package-inspection-started", ());
        progress(packages::InspectionProgress::CHECKING);
        let package = packages::inspect_cancellable(&path, &work, &snapshot, &token)?;
        if offline.is_some() {
            package.require_portable_bundle()?;
        }
        Ok(Some(package))
    });
    tauri::async_runtime::spawn(async move {
        let result = worker.await;
        let state = app.state::<AppState>();
        let mut active = state
            .package_cancel
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(package) = active.as_ref() {
            if package.token.load(Ordering::Acquire) {
                drop(active);
                tauri::async_runtime::spawn_blocking(move || {
                    // Keep the slot occupied while temporary files are removed.
                    drop(result);
                    app.state::<AppState>()
                        .package_cancel
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .take();
                });
                return;
            }
            let result = result.and_then(|result| {
                let Some(package) = result else {
                    return Ok(None);
                };
                let mut view = lock(&state.view)?;
                if !view
                    .snapshot
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &checked_snapshot))
                {
                    return Err("Список устройств изменился. Проверьте пакет повторно.".into());
                }
                let opened = if let Some(directory) = &checked_offline {
                    let opened = lock(&state.opened_offline_set)?;
                    if !opened
                        .as_ref()
                        .is_some_and(|set| Arc::ptr_eq(&set.directory, directory))
                    {
                        return Err("Офлайн-набор изменился. Выберите пакет повторно.".into());
                    }
                    Some(opened)
                } else {
                    None
                };
                let package = Arc::new(package);
                view.package = Some(package.clone());
                drop(opened);
                Ok(Some(package))
            });
            let _ = active.take().unwrap().result.try_send(result);
        }
    });
    receive
        .recv()
        .await
        .ok_or("Проверка пакета завершилась без результата.")?
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PackageProgress {
    request_id: NonZeroU64,
    #[serde(flatten)]
    progress: packages::InspectionProgress,
}

fn restrict_update_targets(
    mut targets: std::collections::HashSet<String>,
    requested: Option<&str>,
) -> AppResult<std::collections::HashSet<String>> {
    if let Some(requested) = requested {
        targets.retain(|target| target.eq_ignore_ascii_case(requested));
        if targets.is_empty() {
            return Err(
                "Windows Update не сопоставил это обновление с выбранным устройством.".into(),
            );
        }
    }
    Ok(targets)
}

#[cfg(test)]
mod update_download_tests {
    use super::restrict_update_targets;
    use std::collections::HashSet;

    #[test]
    fn limits_download_to_the_selected_matching_device() {
        let targets = HashSet::from(["PCI\\FIRST".to_owned(), "PCI\\SECOND".to_owned()]);
        let selected = restrict_update_targets(targets.clone(), Some("pci\\second")).unwrap();
        assert_eq!(selected, HashSet::from(["PCI\\SECOND".to_owned()]));
        assert_eq!(
            restrict_update_targets(targets.clone(), None).unwrap(),
            targets
        );
        assert!(restrict_update_targets(targets, Some("PCI\\OTHER")).is_err());
    }
}

const MIN_WINDOW: (f64, f64) = (780.0, 560.0);

/// The window minimum in logical pixels: 780 x 560, or the work area when that is smaller (200 % on a 1080p screen is 960 x 492).
fn min_window_size(work: tauri::PhysicalSize<u32>, scale: f64) -> tauri::LogicalSize<f64> {
    tauri::LogicalSize::new(
        MIN_WINDOW.0.min(f64::from(work.width) / scale),
        MIN_WINDOW.1.min(f64::from(work.height) / scale),
    )
}

#[cfg(test)]
mod window_size_tests {
    use super::min_window_size;
    use tauri::PhysicalSize;

    #[test]
    fn min_window_size_fits_the_work_area() {
        let cases = [
            ((2560, 1408), 1.0, (780.0, 560.0)),
            ((1920, 1032), 1.5, (780.0, 560.0)),
            ((1920, 1032), 2.0, (780.0, 516.0)),
            ((1280, 752), 2.0, (640.0, 376.0)),
            ((1366, 720), 1.0, (780.0, 560.0)),
        ];
        for ((width, height), scale, (want_width, want_height)) in cases {
            let min = min_window_size(PhysicalSize::new(width, height), scale);
            assert_eq!((min.width, min.height), (want_width, want_height));
        }
    }
}

fn exportable_driver<'a>(
    package: &'a packages::PackageReport,
    inf_path: &str,
) -> AppResult<&'a packages::DriverReport> {
    package
        .drivers
        .iter()
        .find(|driver| driver.inf_path == inf_path)
        .filter(|driver| driver.files_verified && driver.issues.is_empty())
        .ok_or_else(|| "Выберите полностью проверенный INF.".into())
}

#[tauri::command]
async fn export_driver_bundle(
    state: State<'_, AppState>,
    inspection_id: String,
    inf_path: String,
) -> AppResult<bool> {
    let view = state.view.clone();
    let package = lock(&view)?.inspected_package(&inspection_id)?;
    blocking(move || {
        let driver = exportable_driver(&package, &inf_path)?;
        let Some(destination) = rfd::FileDialog::new()
            .add_filter("Переносимый пакет ZIP", &["zip"])
            .set_file_name("driver-package.zip")
            .save_file()
        else {
            return Ok(false);
        };
        lock(&view)?.require_current_inspection(&package)?;
        package.export_driver(driver, &destination)?;
        Ok(true)
    })
    .await
}

#[tauri::command]
async fn stage_offline_driver(
    state: State<'_, AppState>,
    inspection_id: String,
    inf_path: String,
) -> AppResult<Vec<String>> {
    let view = state.view.clone();
    let package = lock(&view)?.inspected_package(&inspection_id)?;
    let staged = state.staged_offline_set.clone();
    blocking(move || {
        let driver = exportable_driver(&package, &inf_path)?;
        let name = Path::new(&driver.inf_path)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Некорректное имя INF.")?;
        let name = packages::offline::display_name(
            name,
            driver.driver_version.as_deref(),
            driver.driver_provider.as_deref(),
        );
        let mut staged = lock(&staged)?;
        if staged.is_none() {
            *staged = Some(OfflineSet::new("offline-stage-")?);
        }
        let set = staged.as_mut().unwrap();
        lock(&view)?.require_current_inspection(&package)?;
        let fingerprint = set.fingerprint_for_staging(driver)?;
        if set.entries.len() >= packages::offline::MAX_ENTRIES {
            return Err(format!(
                "Офлайн-набор вмещает до {} пакетов.",
                packages::offline::MAX_ENTRIES
            ));
        }
        let destination = tempfile::Builder::new()
            .suffix(".zip")
            .tempfile_in(set.directory.path())
            .map_err(|error| error.to_string())?
            .into_temp_path();
        package.export_driver(driver, &destination)?;
        let total_size = set
            .entries
            .iter()
            .map(|entry| entry.path.as_path())
            .chain(std::iter::once(destination.as_ref()))
            .try_fold(0_u64, |total, path| {
                path.metadata().map(|metadata| total + metadata.len())
            })
            .map_err(|error| error.to_string())?;
        if total_size > packages::offline::MAX_TOTAL {
            return Err("Общий размер пакетов в офлайн-наборе превышает 2 ГиБ.".into());
        }
        let view = lock(&view)?;
        view.require_current_inspection(&package)?;
        let path = destination.keep().map_err(|error| error.to_string())?;
        set.entries.push(OfflineDriver {
            name,
            path,
            fingerprint: Some(fingerprint),
        });
        Ok(set.names())
    })
    .await
}

#[tauri::command]
async fn remove_offline_driver(state: State<'_, AppState>, index: usize) -> AppResult<Vec<String>> {
    let staged = state.staged_offline_set.clone();
    blocking(move || {
        let mut staged = lock(&staged)?;
        let set = staged.as_mut().ok_or("Офлайн-набор пуст.")?;
        set.remove(index)
    })
    .await
}

#[tauri::command]
async fn clear_offline_set(state: State<'_, AppState>) -> AppResult<()> {
    let staged = state.staged_offline_set.clone();
    blocking(move || {
        let previous = lock(&staged)?.take();
        drop(previous);
        Ok(())
    })
    .await
}

#[tauri::command]
async fn export_offline_set(state: State<'_, AppState>) -> AppResult<bool> {
    let staged = state.staged_offline_set.clone();
    blocking(move || {
        let set = lock(&staged)?
            .as_ref()
            .filter(|set| set.entries.len() >= packages::offline::MIN_ENTRIES)
            .cloned()
            .ok_or("Добавьте не менее двух проверенных драйверов в офлайн-набор.")?;
        let Some(destination) = rfd::FileDialog::new()
            .add_filter("Офлайн-набор драйверов ZIP", &["zip"])
            .set_file_name("driver-offline-set.zip")
            .save_file()
        else {
            return Ok(false);
        };
        let entries = set
            .entries
            .into_iter()
            .map(|entry| (entry.name, entry.path))
            .collect::<Vec<_>>();
        packages::offline::write(&destination, &entries)?;
        Ok(true)
    })
    .await
}

#[tauri::command]
async fn open_offline_set(state: State<'_, AppState>) -> AppResult<Option<Vec<String>>> {
    let opened = state.opened_offline_set.clone();
    blocking(move || {
        let Some(source) = rfd::FileDialog::new()
            .add_filter("Офлайн-набор драйверов ZIP", &["zip"])
            .pick_file()
        else {
            return Ok(None);
        };
        let mut set = OfflineSet::new("offline-import-")?;
        set.entries = packages::offline::read(&source, set.directory.path())?
            .into_iter()
            .map(|(name, path)| OfflineDriver {
                name,
                path,
                fingerprint: None,
            })
            .collect();
        let names = set.names();
        let previous = lock(&opened)?.replace(set);
        drop(previous);
        Ok(Some(names))
    })
    .await
}

#[tauri::command]
async fn preview_installation(
    state: State<'_, AppState>,
    inspection_id: String,
    inf_path: String,
    instance_id: String,
) -> AppResult<installation::InstallationPreview> {
    let (_, preview) =
        checked_installation(&state, &inspection_id, inf_path, instance_id, None).await?;
    Ok(preview)
}

#[tauri::command]
async fn begin_queue_plan(state: State<'_, AppState>) -> AppResult<String> {
    let mut token = [0; 16];
    getrandom::fill(&mut token).map_err(|error| error.to_string())?;
    let plan_id = hex::encode(token);
    lock(&state.view)?.queue_plan = Some(QueuePlan {
        id: plan_id.clone(),
        snapshot: None,
    });
    let snapshot = blocking(inventory::scan).await;
    lock(&state.view)?.finish_queue_plan(&plan_id, snapshot)?;
    Ok(plan_id)
}

#[tauri::command]
async fn preview_queue_installation(
    state: State<'_, AppState>,
    plan_id: String,
    inspection_id: String,
    inf_path: String,
    instance_id: String,
) -> AppResult<installation::InstallationPreview> {
    let (_, preview) = checked_installation(
        &state,
        &inspection_id,
        inf_path,
        instance_id,
        Some(&plan_id),
    )
    .await?;
    Ok(preview)
}

#[tauri::command]
fn end_queue_plan(state: State<'_, AppState>, plan_id: String) -> AppResult<()> {
    lock(&state.view)?.take_queue_plan(&plan_id);
    Ok(())
}

async fn checked_installation(
    state: &AppState,
    inspection_id: &str,
    inf_path: String,
    instance_id: String,
    plan_id: Option<&str>,
) -> AppResult<(
    Arc<packages::PackageReport>,
    installation::InstallationPreview,
)> {
    let (snapshot, package, queue_snapshot) = {
        let view = lock(&state.view)?;
        let package = view.inspected_package(inspection_id)?;
        let snapshot = view
            .snapshot
            .clone()
            .ok_or("Сначала просканируйте устройства.")?;
        let queue_snapshot = plan_id
            .map(|id| view.queue_plan_snapshot(id).cloned())
            .transpose()?;
        (snapshot, package, queue_snapshot)
    };
    if let Some(key) = &package.update_key
        && update_rules::is_hidden(&state.work, key)?
    {
        return Err("Сначала верните обновление из скрытых.".into());
    }
    let preview = {
        let inspected = package.clone();
        blocking(move || {
            let driver = inspected
                .drivers
                .iter()
                .find(|driver| driver.inf_path == inf_path)
                .ok_or("Этот INF отсутствует в проверенном пакете.")?;
            let evidence = driver
                .candidates
                .iter()
                .find(|item| item.instance_id.eq_ignore_ascii_case(&instance_id))
                .ok_or("Пакет не сопоставлен с выбранным устройством.")?;
            let fresh;
            let inventory = match queue_snapshot.as_deref() {
                Some(snapshot) => snapshot,
                None => {
                    fresh = inventory::scan()?;
                    &fresh
                }
            };
            let device = inventory
                .devices
                .iter()
                .find(|item| item.instance_id.eq_ignore_ascii_case(&instance_id))
                .ok_or("Устройство отсутствует. Повторите сканирование.")?;
            installation::preview(device, driver, evidence, &inspected)
        })
        .await
    };
    let view = lock(&state.view)?;
    view.require_current_inspection(&package)?;
    if !view
        .snapshot
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
    {
        return Err("Результаты изменились. Запросите план повторно.".into());
    }
    if let Some(plan_id) = plan_id {
        view.queue_plan_snapshot(plan_id)?;
    }
    Ok((package, preview?))
}

#[tauri::command]
async fn create_driver_backup(
    state: State<'_, AppState>,
    inspection_id: String,
    inf_path: String,
    instance_id: String,
    current_inf: String,
    current_version: String,
) -> AppResult<installation::DriverBackup> {
    let (package, plan) =
        checked_installation(&state, &inspection_id, inf_path, instance_id.clone(), None).await?;
    if !plan
        .current_inf
        .as_deref()
        .is_some_and(|inf| inf.eq_ignore_ascii_case(&current_inf))
        || plan.current_version.as_deref() != Some(&current_version)
    {
        return Err("Текущий драйвер изменился. Откройте план повторно.".into());
    }
    let work = state.work.clone();
    let view = state.view.clone();
    blocking(move || {
        lock(&view)?.require_current_inspection(&package)?;
        installation::backup_current(&work, &instance_id, &current_inf, &current_version)
    })
    .await
}

#[tauri::command]
async fn backup_all_drivers(
    state: State<'_, AppState>,
    on_progress: tauri::ipc::Channel<installation::BackupAllProgress>,
) -> AppResult<installation::BackupAllReport> {
    // Held for the whole batch: blocks closing the window, the self-update restart, and applying or restoring a driver.
    let guard = ChangeGuard::acquire(&state.change_in_progress)
        .ok_or("Дождитесь завершения текущей операции.")?;
    let token = Arc::new(AtomicBool::new(false));
    {
        let mut active = lock(&state.backup_cancel)?;
        if active.is_some() {
            return Err("Резервное копирование уже выполняется.".into());
        }
        *active = Some(token.clone());
    }
    let work = state.work.clone();
    let result = blocking(move || {
        let _guard = guard;
        installation::backup_all::run(&work, &token, |progress| {
            let _ = on_progress.send(progress);
        })
    })
    .await;
    *lock(&state.backup_cancel)? = None;
    result
}

#[tauri::command]
fn cancel_backup_all(state: State<'_, AppState>) -> AppResult<bool> {
    if let Some(token) = lock(&state.backup_cancel)?.as_ref() {
        token.store(true, Ordering::Release);
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
async fn list_driver_backups(
    state: State<'_, AppState>,
    instance_id: Option<String>,
) -> AppResult<Vec<installation::LibraryBackup>> {
    let work = state.work.clone();
    blocking(move || installation::list_with_sizes(&work, instance_id.as_deref())).await
}

/// Deletes one listed backup copy. Held under `ChangeGuard` like apply and restore: it blocks closing the window and the self-update
/// restart, and refuses while another change or the batch backup runs in this window.
#[tauri::command]
async fn delete_driver_backup(
    state: State<'_, AppState>,
    directory: PathBuf,
    expected_sha256: Option<String>,
    instance_id: String,
    newest: bool,
) -> AppResult<bool> {
    let guard = ChangeGuard::acquire(&state.change_in_progress)
        .ok_or("Дождитесь завершения текущей операции.")?;
    let work = state.work.clone();
    blocking(move || {
        let _guard = guard;
        installation::delete_backup(
            &work,
            &directory,
            expected_sha256.as_deref(),
            &instance_id,
            newest,
        )
    })
    .await
}

#[tauri::command]
async fn verify_driver_backup(
    state: State<'_, AppState>,
    directory: String,
    expected_sha256: Option<String>,
    instance_id: String,
) -> AppResult<installation::VerifiedBackup> {
    let work = state.work.clone();
    blocking(move || {
        installation::verify_backup(
            &work,
            std::path::Path::new(&directory),
            expected_sha256.as_deref(),
            &instance_id,
        )
    })
    .await
}

#[tauri::command]
async fn restore_driver_backup(
    state: State<'_, AppState>,
    directory: PathBuf,
    expected_sha256: String,
    instance_id: String,
    current_inf: String,
    current_version: String,
    restore_point: bool,
) -> AppResult<installation::history::ChangeResult> {
    installation::current_binding(
        state.snapshot()?.as_ref(),
        &instance_id,
        &current_inf,
        &current_version,
    )?;
    let guard = ChangeGuard::acquire(&state.change_in_progress)
        .ok_or("Дождитесь завершения текущей операции.")?;
    let work = state.work.clone();
    blocking(move || {
        let _guard = guard;
        let verified =
            installation::verify_backup(&work, &directory, Some(&expected_sha256), &instance_id)?;
        if !verified.restore_supported {
            return Err("Для восстановления нужна сохранённая контрольная сумма.".into());
        }
        let request = installation::restore_process::RestoreRequest {
            history_id: None,
            restore_point,
            work,
            instance_id,
            current_inf,
            current_version,
            action: installation::restore_process::DriverRequest::Backup {
                directory,
                sha256: expected_sha256,
                update: None,
            },
        };
        installation::history::launch(
            request,
            installation::history::DriverAction::Restore,
            Some(verified.driver_version),
            Some(verified.expected_driver),
            None,
        )
    })
    .await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallationRequest {
    inspection_id: String,
    inf_path: String,
    instance_id: String,
    current_inf: String,
    current_version: String,
    backup_directory: PathBuf,
    backup_sha256: String,
    operation_id: Option<String>,
    #[serde(default)]
    restore_point: bool,
}

#[tauri::command]
async fn apply_driver_update(
    state: State<'_, AppState>,
    selection: InstallationRequest,
) -> AppResult<installation::history::ChangeResult> {
    let (package, plan) = checked_installation(
        &state,
        &selection.inspection_id,
        selection.inf_path.clone(),
        selection.instance_id.clone(),
        None,
    )
    .await?;
    if !plan.allows_update(&selection.current_inf, &selection.current_version) {
        return Err("Установка заблокирована. Повторите проверку и откройте новый план.".into());
    }
    let guard = ChangeGuard::acquire(&state.change_in_progress)
        .ok_or("Дождитесь завершения текущей операции.")?;
    let work = state.work.clone();
    let view = state.view.clone();
    blocking(move || {
        let _guard = guard;
        let driver = package
            .drivers
            .iter()
            .find(|driver| driver.inf_path == selection.inf_path)
            .ok_or("INF отсутствует в проверенном пакете.")?;
        let update = installation::restore_process::UpdateSource {
            path: package.driver_source(driver)?,
            fingerprint: installation::package_fingerprint(driver)?,
        };
        let expected = installation::history::ExpectedDriver::Oem {
            fingerprint: update.fingerprint.clone(),
        };
        let selected_version = driver
            .driver_version
            .clone()
            .ok_or("Версия драйвера неизвестна.")?;
        let request = installation::restore_process::RestoreRequest {
            history_id: None,
            restore_point: selection.restore_point,
            work,
            instance_id: selection.instance_id,
            current_inf: selection.current_inf,
            current_version: selection.current_version,
            action: installation::restore_process::DriverRequest::Backup {
                directory: selection.backup_directory,
                sha256: selection.backup_sha256,
                update: Some(update),
            },
        };
        lock(&view)?.require_current_inspection(&package)?;
        let outcome = installation::history::launch(
            request,
            installation::history::DriverAction::Update,
            Some(selected_version),
            Some(expected),
            selection.operation_id.as_deref(),
        );
        drop(package);
        outcome
    })
    .await
}

#[tauri::command]
async fn rollback_driver_with_windows(
    state: State<'_, AppState>,
    instance_id: String,
    current_inf: String,
    current_version: String,
    restore_point: bool,
) -> AppResult<installation::history::ChangeResult> {
    installation::current_binding(
        state.snapshot()?.as_ref(),
        &instance_id,
        &current_inf,
        &current_version,
    )?;
    let guard = ChangeGuard::acquire(&state.change_in_progress)
        .ok_or("Дождитесь завершения текущей операции.")?;
    let work = state.work.clone();
    blocking(move || {
        let _guard = guard;
        let request = installation::restore_process::RestoreRequest {
            history_id: None,
            restore_point,
            work,
            instance_id,
            current_inf,
            current_version,
            action: installation::restore_process::DriverRequest::SystemRollback,
        };
        installation::history::launch(
            request,
            installation::history::DriverAction::SystemRollback,
            None,
            Some(installation::history::ExpectedDriver::SystemRollback),
            None,
        )
    })
    .await
}

#[tauri::command]
async fn list_driver_changes(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<Vec<installation::history::DriverChange>> {
    let work = state.work.clone();
    let snapshot = state.snapshot().ok();
    blocking(move || installation::history::list(&work, &instance_id, snapshot.as_deref())).await
}

#[tauri::command]
async fn list_recent_driver_changes(
    state: State<'_, AppState>,
    mut known_instance_ids: Vec<String>,
) -> AppResult<Vec<installation::history::DriverChange>> {
    let work = state.work.clone();
    let snapshot = state.snapshot().ok();
    blocking(move || {
        if let Some(snapshot) = snapshot {
            known_instance_ids.extend(
                snapshot
                    .devices
                    .iter()
                    .map(|device| device.instance_id.clone()),
            );
        }
        if let Ok(backups) = installation::list_backups(&work, None) {
            known_instance_ids.extend(backups.into_iter().map(|backup| backup.instance_id));
        }
        installation::history::list_recent(&work, &known_instance_ids)
    })
    .await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AppUpdateInfo {
    version: &'static str,
    can_update: bool,
}

#[tauri::command]
fn app_update_info(state: State<'_, AppState>) -> AppUpdateInfo {
    AppUpdateInfo {
        version: env!("CARGO_PKG_VERSION"),
        can_update: state.portable_root.is_some(),
    }
}

#[tauri::command]
fn notify_app_ready() {
    self_update::signal_ready();
}

#[tauri::command]
async fn check_app_update(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> AppResult<&'static str> {
    let root = state
        .portable_root
        .clone()
        .ok_or("В этой сборке обновление приложения недоступно.")?;
    let active = state.change_in_progress.clone();
    blocking(move || {
        let mut approved = false;
        let outcome = self_update::check_and_prompt(
            &root,
            || ChangeGuard::acquire(&active),
            || {
                approved = true;
                let _ = app.emit("app-update-downloading", ());
            },
        )
        .map_err(|error| {
            let message = error.to_string();
            if approved {
                let _ = app.emit("app-update-download-failed", &message);
            }
            message
        })?;
        Ok(match outcome {
            self_update::Outcome::Current => "current",
            self_update::Outcome::NoRelease => "no_release",
            self_update::Outcome::Busy => "busy",
            self_update::Outcome::UpdatingElsewhere => "updating_elsewhere",
            self_update::Outcome::AlreadyInstalled => "already_installed",
            self_update::Outcome::Declined => "declined",
            self_update::Outcome::Restart(_guard) => {
                app.exit(0);
                "restarting"
            }
        })
    })
    .await
}

fn main() {
    if let Some(exit) = installation::restore_process::dispatch() {
        std::process::exit(exit);
    }
    let portable_root = self_update::root();
    let update_root = portable_root
        .clone()
        .filter(|_| unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() == 0 });
    if update_root.as_deref().is_some_and(self_update::try_forward) {
        self_update::signal_ready();
        return;
    }
    // Held until the process ends: tells later windows that this one exists, and tells this one whether it may sweep crash leftovers.
    let (_instance, sole) = installation::claim_instance();
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if window
                    .state::<AppState>()
                    .change_in_progress
                    .load(Ordering::Acquire)
                {
                    api.prevent_close();
                    let _ = window.emit("operation-in-progress", ());
                }
            }
            // shortcut: the minimum is re-clamped only on a scale change, for the monitor the window reports then; not verified with two monitors, check there if a window stays larger than a screen.
            tauri::WindowEvent::ScaleFactorChanged { .. } => {
                if let Ok(Some(monitor)) = window.current_monitor() {
                    let min = min_window_size(monitor.work_area().size, monitor.scale_factor());
                    let _ = window.set_min_size(Some(min));
                }
            }
            _ => {}
        })
        .setup(move |app| {
            let executable = std::env::current_exe()?;
            let work = std::env::var_os("DRIVERUPDATER_RUST_WORKDIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    portable_root
                        .as_deref()
                        .unwrap_or_else(|| executable.parent().unwrap())
                        .join(".data")
                });
            std::fs::create_dir_all(&work)?;
            let work = std::path::absolute(work)?;
            // Named before the window exists, so this process has no scratch folder of its own yet; removed in the background.
            let leftovers = installation::leftovers(&work, sole);
            tauri::async_runtime::spawn_blocking(move || installation::remove_leftovers(leftovers));
            let webview_data = work.join("webview");
            let change_in_progress = Arc::new(AtomicBool::new(false));
            app.manage(AppState {
                view: Arc::new(Mutex::new(CheckedView::default())),
                work,
                portable_root: update_root.clone(),
                update_cancel: Mutex::new(None),
                package_cancel: Mutex::new(None),
                backup_cancel: Mutex::new(None),
                staged_offline_set: Arc::new(Mutex::new(None)),
                opened_offline_set: Arc::new(Mutex::new(None)),
                change_in_progress,
            });
            // The default size and the minimum shrink to the primary work area (a 150 % 1080p laptop offers 1280 x 672 logical),
            // so the custom title bar, the only drag region, never starts above the screen.
            let min = app.primary_monitor()?.map_or(
                tauri::LogicalSize::new(MIN_WINDOW.0, MIN_WINDOW.1),
                |monitor| min_window_size(monitor.work_area().size, monitor.scale_factor()),
            );
            let window =
                WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                    .title("Драйверы Windows")
                    .inner_size(1180.0, 800.0)
                    .min_inner_size(min.width, min.height)
                    .prevent_overflow()
                    // shortcut: the native background is light, so a saved dark theme can flash light for one frame at start; set it from the theme via setBackgroundColor (needs the capability) if anyone sees it.
                    .background_color(tauri::window::Color(255, 253, 251, 255))
                    .decorations(false)
                    .data_directory(webview_data)
                    .center();
            // Debug builds only: the WebView2 runtime on GitHub runners ignores WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS,
            // so the UI test's debugging port is passed explicitly next to wry's default arguments.
            #[cfg(debug_assertions)]
            let window = match std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
                Ok(extra) if !extra.trim().is_empty() => window.additional_browser_args(&format!(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required {extra}"
                )),
                _ => window,
            };
            window.build()?;

            if update_root.is_some() {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let _ = check_app_update(handle.clone(), handle.state::<AppState>()).await;
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_update_info,
            notify_app_ready,
            check_app_update,
            scan_inventory,
            save_report,
            search_updates,
            cancel_search,
            cached_updates,
            open_catalog,
            search_catalog,
            catalog_download_url,
            export_device_profile,
            open_device_profile_catalog,
            open_update_catalog,
            list_update_rules,
            set_update_rule,
            clear_update_rule,
            inspect_package,
            export_driver_bundle,
            stage_offline_driver,
            remove_offline_driver,
            clear_offline_set,
            export_offline_set,
            open_offline_set,
            cancel_package,
            preview_installation,
            begin_queue_plan,
            preview_queue_installation,
            end_queue_plan,
            create_driver_backup,
            backup_all_drivers,
            cancel_backup_all,
            list_driver_backups,
            delete_driver_backup,
            verify_driver_backup,
            restore_driver_backup,
            rollback_driver_with_windows,
            apply_driver_update,
            list_recent_driver_changes,
            list_driver_changes
        ])
        .run(tauri::generate_context!())
        .expect("Driver Updater failed to start");
}
