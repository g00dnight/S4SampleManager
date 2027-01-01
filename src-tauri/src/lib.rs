mod commands;
mod domain;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::validate_s4_root,
            commands::validate_usb_root,
            commands::validate_transfer_roots,
            commands::validate_storage_folder_name,
            commands::validate_usb_destination,
            commands::scan_sample_tree,
            commands::scan_unused_samples,
            commands::delete_unused_samples,
            commands::create_transfer_plan,
            commands::get_transfer_plan,
            commands::list_transfer_plans,
            commands::remove_transfer_plan,
            commands::resolve_plan_collision,
            commands::approve_transfer_plan,
            commands::execute_copy_plan,
            commands::execute_project_updates,
            commands::execute_source_deletion
        ])
        .run(tauri::generate_context!())
        .expect("error while running S4SampleManager");
}
