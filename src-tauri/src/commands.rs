use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter, Manager};

use crate::domain::{
    cleanup, deletion, filesystem, plan_store, planning, project_updates, samples, transfer,
    CleanupDeletionResult, CleanupSelection, SampleTreeNode, StorageFolderSegment, TransferPlan,
    TransferPlanSummary, UnusedSampleScan,
};

#[tauri::command]
pub fn validate_s4_root(path: String) -> Result<String, String> {
    filesystem::validate_s4_root(Path::new(&path)).map(|root| root.display().to_string())
}

#[tauri::command]
pub fn validate_usb_root(path: String) -> Result<String, String> {
    filesystem::validate_usb_root(Path::new(&path)).map(|root| root.display().to_string())
}

#[tauri::command]
pub fn validate_transfer_roots(s4_root: String, usb_root: String) -> Result<(), String> {
    filesystem::validate_transfer_roots(Path::new(&s4_root), Path::new(&usb_root))
}

#[tauri::command]
pub fn validate_storage_folder_name(value: String) -> Result<(), String> {
    StorageFolderSegment::new(value).map(|_| ())
}

#[tauri::command]
pub fn validate_usb_destination(usb_root: String, selected_path: String) -> Result<String, String> {
    filesystem::relative_usb_destination(Path::new(&usb_root), Path::new(&selected_path))
}

#[tauri::command]
pub fn scan_sample_tree(s4_root: String) -> Result<Vec<SampleTreeNode>, String> {
    samples::scan_sample_tree(Path::new(&s4_root))
}

#[tauri::command]
pub async fn scan_unused_samples(
    s4_root: String,
    usb_root: Option<String>,
    internal_storage_folder: String,
    external_storage_folder: String,
) -> Result<UnusedSampleScan, String> {
    tauri::async_runtime::spawn_blocking(move || {
        cleanup::scan_unused_samples(
            Path::new(&s4_root),
            usb_root.as_deref().map(Path::new),
            &internal_storage_folder,
            &external_storage_folder,
        )
    })
    .await
    .map_err(|error| format!("Unused-sample scan worker failed: {error}"))?
}

#[tauri::command]
pub async fn delete_unused_samples(
    app: AppHandle,
    s4_root: String,
    usb_root: Option<String>,
    internal_storage_folder: String,
    external_storage_folder: String,
    selections: Vec<CleanupSelection>,
    remove_empty_folders: bool,
) -> Result<CleanupDeletionResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        cleanup::delete_unused_samples(
            Path::new(&s4_root),
            usb_root.as_deref().map(Path::new),
            &internal_storage_folder,
            &external_storage_folder,
            &selections,
            remove_empty_folders,
            |progress| {
                let _ = app.emit("cleanup-progress", progress);
            },
        )
    })
    .await
    .map_err(|error| format!("Cleanup deletion worker failed: {error}"))?
}

#[tauri::command]
pub fn create_transfer_plan(
    app: AppHandle,
    s4_root: String,
    usb_root: String,
    destination_folder: String,
    selected_paths: Vec<String>,
    internal_storage_folder: String,
    external_storage_folder: String,
) -> Result<TransferPlan, String> {
    let plan = planning::create_transfer_plan(
        Path::new(&s4_root),
        Path::new(&usb_root),
        &destination_folder,
        &selected_paths,
        &internal_storage_folder,
        &external_storage_folder,
    )?;
    plan_store::save(&plans_directory(&app)?, &plan)?;
    Ok(plan)
}

#[tauri::command]
pub fn get_transfer_plan(app: AppHandle, plan_id: String) -> Result<TransferPlan, String> {
    plan_store::load(&plans_directory(&app)?, &plan_id)
}

#[tauri::command]
pub fn list_transfer_plans(app: AppHandle) -> Result<Vec<TransferPlanSummary>, String> {
    plan_store::list(&plans_directory(&app)?)
}

#[tauri::command]
pub fn remove_transfer_plan(app: AppHandle, plan_id: String) -> Result<(), String> {
    plan_store::remove(&plans_directory(&app)?, &plan_id)
}

#[tauri::command]
pub fn resolve_plan_collision(
    app: AppHandle,
    plan_id: String,
    entry_index: usize,
    resolution: String,
) -> Result<TransferPlan, String> {
    let directory = plans_directory(&app)?;
    let mut plan = plan_store::load(&directory, &plan_id)?;
    planning::resolve_collision(&mut plan, entry_index, &resolution)?;
    plan_store::save(&directory, &plan)?;
    Ok(plan)
}

#[tauri::command]
pub fn approve_transfer_plan(app: AppHandle, plan_id: String) -> Result<TransferPlan, String> {
    let directory = plans_directory(&app)?;
    let mut plan = plan_store::load(&directory, &plan_id)?;
    planning::approve_transfer_plan(&mut plan)?;
    plan_store::save(&directory, &plan)?;
    Ok(plan)
}

#[tauri::command]
pub async fn execute_copy_plan(app: AppHandle, plan_id: String) -> Result<TransferPlan, String> {
    let directory = plans_directory(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        transfer::execute_copies(&directory, &plan_id, |progress| {
            let _ = app.emit("transfer-progress", progress);
        })
    })
    .await
    .map_err(|error| format!("Copy worker failed: {error}"))?
}

#[tauri::command]
pub async fn execute_project_updates(
    app: AppHandle,
    plan_id: String,
) -> Result<TransferPlan, String> {
    let directory = plans_directory(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        project_updates::execute_project_updates(&directory, &plan_id, |progress| {
            let _ = app.emit("transfer-progress", progress);
        })
    })
    .await
    .map_err(|error| format!("Project-update worker failed: {error}"))?
}

#[tauri::command]
pub async fn execute_source_deletion(
    app: AppHandle,
    plan_id: String,
    remove_empty_folders: bool,
) -> Result<TransferPlan, String> {
    let directory = plans_directory(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        deletion::execute_source_deletion(&directory, &plan_id, remove_empty_folders, |progress| {
            let _ = app.emit("transfer-progress", progress);
        })
    })
    .await
    .map_err(|error| format!("Source-deletion worker failed: {error}"))?
}

fn plans_directory(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|path| path.join("plans"))
        .map_err(|error| format!("Cannot locate application data folder: {error}"))
}
