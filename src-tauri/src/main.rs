#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod installation;
mod inventory;
mod packages;
mod self_update;
mod updates;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

struct AppState {
    view: Mutex<CheckedView>,
    work: PathBuf,
    update_cancel: Mutex<Option<Arc<AtomicBool>>>,
    package_cancel: Mutex<Option<Arc<AtomicBool>>>,
}

#[derive(Default)]
struct CheckedView {
    snapshot: Option<Arc<inventory::InventorySnapshot>>,
    package: Option<Arc<packages::PackageReport>>,
    updates: Option<Arc<updates::WindowsUpdateResult>>,
}

type AppResult<T> = Result<T, String>;

impl AppState {
    fn snapshot(&self) -> AppResult<Arc<inventory::InventorySnapshot>> {
        self.view
            .lock()
            .map_err(|error| error.to_string())?
            .snapshot
            .clone()
            .ok_or_else(|| "Сначала просканируйте устройства.".into())
    }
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
    cancel_search(state.clone())?;
    cancel_package(state.clone())?;
    let snapshot = Arc::new(blocking(inventory::scan).await?);
    *state.view.lock().map_err(|error| error.to_string())? = CheckedView {
        snapshot: Some(snapshot.clone()),
        ..Default::default()
    };
    Ok(snapshot)
}

#[tauri::command]
async fn save_report(state: State<'_, AppState>) -> AppResult<Option<String>> {
    let snapshot = state.snapshot()?;
    blocking(move || {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Отчёт JSON", &["json"])
            .set_file_name("driver-inventory.json")
            .save_file()
        else {
            return Ok(None);
        };

        inventory::save_report(&snapshot, &path)?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
}

#[tauri::command]
async fn search_updates(
    state: State<'_, AppState>,
) -> AppResult<Arc<updates::WindowsUpdateResult>> {
    let snapshot = state.snapshot()?;
    let token = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .update_cancel
            .lock()
            .map_err(|error| error.to_string())?;
        if active.is_some() {
            return Err("Поиск обновлений уже выполняется.".into());
        }
        *active = Some(token.clone());
    }
    let checked_snapshot = snapshot.clone();
    let worker_token = token.clone();
    let result = blocking(move || updates::search_cancellable(&snapshot, &worker_token)).await;
    *state
        .update_cancel
        .lock()
        .map_err(|error| error.to_string())? = None;
    let result = Arc::new(result?);
    if token.load(Ordering::Relaxed) {
        return Err("Поиск обновлений отменён.".into());
    }
    let mut view = state.view.lock().map_err(|error| error.to_string())?;
    if !view
        .snapshot
        .as_ref()
        .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &checked_snapshot))
    {
        return Err("Список устройств изменился. Запустите поиск повторно.".into());
    }
    view.updates = Some(result.clone());
    Ok(result)
}

#[tauri::command]
fn cancel_search(state: State<'_, AppState>) -> AppResult<()> {
    if let Some(token) = state
        .update_cancel
        .lock()
        .map_err(|error| error.to_string())?
        .as_ref()
    {
        token.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[tauri::command]
fn open_catalog(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let snapshot = state.snapshot()?;
    let id = snapshot
        .devices
        .iter()
        .find(|device| device.instance_id.eq_ignore_ascii_case(&instance_id))
        .and_then(|device| device.hardware_ids.first())
        .ok_or("У устройства нет аппаратного идентификатора.")?;
    let mut url = reqwest::Url::parse("https://www.catalog.update.microsoft.com/Search.aspx")
        .map_err(|error| error.to_string())?;
    url.query_pairs_mut().append_pair("q", id);
    app.opener()
        .open_url(url.to_string(), None::<&str>)
        .map_err(|error| error.to_string())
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
fn open_update_catalog(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key: String,
) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let view = state.view.lock().map_err(|error| error.to_string())?;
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
struct UpdateDownload {
    key: String,
    index: usize,
}

#[tauri::command]
fn cancel_package(state: State<'_, AppState>) -> AppResult<()> {
    if let Some(token) = state
        .package_cancel
        .lock()
        .map_err(|error| error.to_string())?
        .as_ref()
    {
        token.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[tauri::command]
async fn inspect_package(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    url: Option<String>,
    update: Option<UpdateDownload>,
) -> AppResult<Option<Arc<packages::PackageReport>>> {
    let (snapshot, linked) = {
        let view = state.view.lock().map_err(|error| error.to_string())?;
        let snapshot = view
            .snapshot
            .clone()
            .ok_or("Сначала просканируйте устройства.")?;
        let linked = update
            .map(|selection| {
                if url.is_some() {
                    return Err("Выберите один источник пакета.".to_owned());
                }
                let candidate = find_update(&view, &selection.key)?;
                let package = candidate
                    .packages
                    .get(selection.index)
                    .ok_or("Ссылка на пакет больше недоступна.")?;
                let targets: std::collections::HashSet<_> = candidate
                    .matches
                    .iter()
                    .map(|target| target.instance_id.to_ascii_uppercase())
                    .collect();
                Ok((package.url.clone(), targets))
            })
            .transpose()?;
        (snapshot, linked)
    };
    let work = state.work.join("packages");
    let token = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .package_cancel
            .lock()
            .map_err(|error| error.to_string())?;
        if active.is_some() {
            return Err("Проверка пакета уже выполняется.".into());
        }
        *active = Some(token.clone());
    }
    let checked_snapshot = snapshot.clone();
    let worker_cancel = token.clone();
    let result = blocking(move || {
        let token = worker_cancel;
        if let Some((url, targets)) = linked {
            let mut package =
                packages::download_and_inspect_cancellable(url.as_str(), &work, &snapshot, &token)?;
            for driver in &mut package.drivers {
                driver
                    .candidates
                    .retain(|match_| targets.contains(&match_.instance_id.to_ascii_uppercase()));
            }
            package.drivers.sort_by_key(|driver| {
                !driver
                    .candidates
                    .iter()
                    .any(|match_| match_.match_kind == "hardware")
            });
            return Ok(Some(package));
        }
        if let Some(url) = url {
            return packages::download_and_inspect_cancellable(&url, &work, &snapshot, &token)
                .map(Some);
        }

        let Some(path) = rfd::FileDialog::new()
            .add_filter("Пакеты драйверов", &["inf", "zip", "cab"])
            .pick_file()
        else {
            return Ok(None);
        };
        let _ = app.emit("package-inspection-started", ());
        packages::inspect_cancellable(&path, &work, &snapshot, &token).map(Some)
    })
    .await;
    *state
        .package_cancel
        .lock()
        .map_err(|error| error.to_string())? = None;
    let Some(package) = result? else {
        return Ok(None);
    };
    if token.load(Ordering::Relaxed) {
        return Err("Проверка пакета отменена.".into());
    }
    let mut view = state.view.lock().map_err(|error| error.to_string())?;
    if !view
        .snapshot
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &checked_snapshot))
    {
        return Err("Список устройств изменился. Проверьте пакет повторно.".into());
    }
    let package = Arc::new(package);
    view.package = Some(package.clone());
    Ok(Some(package))
}

#[tauri::command]
async fn preview_installation(
    state: State<'_, AppState>,
    package_sha256: String,
    inf_path: String,
    instance_id: String,
) -> AppResult<installation::InstallationPreview> {
    let (snapshot, package) = {
        let view = state.view.lock().map_err(|error| error.to_string())?;
        let snapshot = view
            .snapshot
            .clone()
            .ok_or("Сначала просканируйте устройства.")?;
        let package = view
            .package
            .as_ref()
            .filter(|report| report.sha256 == package_sha256)
            .cloned()
            .ok_or("Проверьте этот пакет повторно.")?;
        (snapshot, package)
    };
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
            let fresh = inventory::scan()?;
            let device = fresh
                .devices
                .iter()
                .find(|item| item.instance_id.eq_ignore_ascii_case(&instance_id))
                .ok_or("Устройство отсутствует. Повторите сканирование.")?;
            installation::preview(device, driver, evidence, &inspected)
        })
        .await?
    };
    let view = state.view.lock().map_err(|error| error.to_string())?;
    if !view
        .snapshot
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
        || !view
            .package
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &package))
    {
        return Err("Результаты изменились. Запросите план повторно.".into());
    }
    Ok(preview)
}

#[tauri::command]
async fn create_driver_backup(
    state: State<'_, AppState>,
    package_sha256: String,
    inf_path: String,
    instance_id: String,
    current_inf: String,
    current_version: String,
) -> AppResult<installation::DriverBackup> {
    let plan =
        preview_installation(state.clone(), package_sha256, inf_path, instance_id.clone()).await?;
    if !plan
        .current_inf
        .as_deref()
        .is_some_and(|inf| inf.eq_ignore_ascii_case(&current_inf))
        || plan.current_version.as_deref() != Some(&current_version)
    {
        return Err("Текущий драйвер изменился. Откройте план повторно.".into());
    }
    let work = state.work.clone();
    blocking(move || {
        installation::backup_current(&work, &instance_id, &current_inf, &current_version)
    })
    .await
}

#[tauri::command]
async fn list_driver_backups(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<Vec<installation::DriverBackup>> {
    let work = state.work.clone();
    blocking(move || installation::list_backups(&work, &instance_id)).await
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
) -> AppResult<installation::history::ChangeResult> {
    installation::current_binding(
        state.snapshot()?.as_ref(),
        &instance_id,
        &current_inf,
        &current_version,
    )?;
    let work = state.work.clone();
    blocking(move || {
        let verified =
            installation::verify_backup(&work, &directory, Some(&expected_sha256), &instance_id)?;
        if !verified.restore_supported {
            return Err("Для восстановления нужна сохранённая контрольная сумма.".into());
        }
        let request = installation::restore_process::RestoreRequest {
            work,
            directory,
            sha256: expected_sha256,
            update: None,
            instance_id,
            current_inf,
            current_version,
        };
        installation::history::launch(
            request,
            installation::history::DriverAction::Restore,
            verified.driver_version,
        )
    })
    .await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallationRequest {
    package_sha256: String,
    inf_path: String,
    instance_id: String,
    current_inf: String,
    current_version: String,
    backup_directory: PathBuf,
    backup_sha256: String,
}

#[tauri::command]
async fn apply_driver_update(
    state: State<'_, AppState>,
    selection: InstallationRequest,
) -> AppResult<installation::history::ChangeResult> {
    let plan = preview_installation(
        state.clone(),
        selection.package_sha256.clone(),
        selection.inf_path.clone(),
        selection.instance_id.clone(),
    )
    .await?;
    if plan
        .blockers
        .iter()
        .any(|code| *code != "backup_not_created")
        || !plan
            .current_inf
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(&selection.current_inf))
        || plan.current_version.as_deref() != Some(&selection.current_version)
    {
        return Err("Установка заблокирована. Повторите проверку и откройте новый план.".into());
    }
    let package = {
        let view = state.view.lock().map_err(|error| error.to_string())?;
        view.package
            .as_ref()
            .filter(|report| report.sha256 == selection.package_sha256)
            .cloned()
            .ok_or("Проверьте пакет повторно.")?
    };
    let work = state.work.clone();
    blocking(move || {
        let driver = package
            .drivers
            .iter()
            .find(|driver| driver.inf_path == selection.inf_path)
            .ok_or("INF отсутствует в проверенном пакете.")?;
        let update = installation::restore_process::UpdateSource {
            path: package.driver_source(driver)?,
            fingerprint: installation::package_fingerprint(driver)?,
        };
        let selected_version = driver
            .driver_version
            .clone()
            .ok_or("Версия драйвера неизвестна.")?;
        let request = installation::restore_process::RestoreRequest {
            work,
            directory: selection.backup_directory,
            sha256: selection.backup_sha256,
            instance_id: selection.instance_id,
            current_inf: selection.current_inf,
            current_version: selection.current_version,
            update: Some(update),
        };
        let outcome = installation::history::launch(
            request,
            installation::history::DriverAction::Update,
            selected_version,
        );
        drop(package);
        outcome
    })
    .await
}

#[tauri::command]
async fn list_driver_changes(
    state: State<'_, AppState>,
    instance_id: String,
) -> AppResult<Vec<installation::history::DriverChange>> {
    let work = state.work.clone();
    blocking(move || installation::history::list(&work, &instance_id)).await
}

fn main() {
    if let Some(exit) = installation::restore_process::dispatch() {
        std::process::exit(exit);
    }
    let portable_root = self_update::root();
    if portable_root
        .as_deref()
        .is_some_and(self_update::try_forward)
    {
        self_update::signal_ready();
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(move |app| {
            let executable = std::env::current_exe()?;
            let work = std::env::var_os("DRIVERUPDATER_RUST_WORKDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    portable_root
                        .as_deref()
                        .unwrap_or_else(|| executable.parent().unwrap())
                        .join(".data")
                });
            std::fs::create_dir_all(&work)?;
            let work = std::path::absolute(work)?;
            let webview_data = work.join("webview");
            app.manage(AppState {
                view: Mutex::new(CheckedView::default()),
                work,
                update_cancel: Mutex::new(None),
                package_cancel: Mutex::new(None),
            });
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Драйверы Windows")
                .inner_size(1180.0, 800.0)
                .min_inner_size(780.0, 560.0)
                .background_color(tauri::window::Color(17, 17, 19, 255))
                .decorations(false)
                .data_directory(webview_data)
                .center()
                .build()?;

            self_update::signal_ready();
            if let Some(root) = portable_root.clone() {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if self_update::check_and_prompt(&root).unwrap_or(false) {
                        handle.exit(0);
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            scan_inventory,
            save_report,
            search_updates,
            cancel_search,
            open_catalog,
            open_update_catalog,
            inspect_package,
            cancel_package,
            preview_installation,
            create_driver_backup,
            list_driver_backups,
            verify_driver_backup,
            restore_driver_backup,
            apply_driver_update,
            list_driver_changes
        ])
        .run(tauri::generate_context!())
        .expect("Driver Updater failed to start");
}
