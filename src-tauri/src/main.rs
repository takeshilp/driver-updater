#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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
    inventory: Mutex<Option<Arc<inventory::InventorySnapshot>>>,
    work: PathBuf,
    update_cancel: Mutex<Option<Arc<AtomicBool>>>,
    package_cancel: Mutex<Option<Arc<AtomicBool>>>,
}

type AppResult<T> = Result<T, String>;

impl AppState {
    fn snapshot(&self) -> AppResult<Arc<inventory::InventorySnapshot>> {
        self.inventory
            .lock()
            .map_err(|error| error.to_string())?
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
    let snapshot = Arc::new(blocking(inventory::scan).await?);
    *state.inventory.lock().map_err(|error| error.to_string())? = Some(snapshot.clone());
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
async fn search_updates(state: State<'_, AppState>) -> AppResult<updates::WindowsUpdateResult> {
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
    let result = blocking(move || updates::search_cancellable(&snapshot, &token)).await;
    *state
        .update_cancel
        .lock()
        .map_err(|error| error.to_string())? = None;
    result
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
) -> AppResult<Option<packages::PackageReport>> {
    let snapshot = state.snapshot()?;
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
    let result = blocking(move || {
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
    result
}
fn main() {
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
                inventory: Mutex::new(None),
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
            inspect_package,
            cancel_package
        ])
        .run(tauri::generate_context!())
        .expect("Driver Updater failed to start");
}
