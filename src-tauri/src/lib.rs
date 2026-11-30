mod editor;

use editor::Editor;
use tauri::Manager;

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            app.manage(Editor::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            editor::choose_video,
            editor::choose_session,
            editor::save_session,
            editor::analyze_video,
            editor::timeline_thumbnails,
            editor::timeline_waveform,
            editor::step_frame,
            editor::copy_description,
            editor::save_description,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Gameplay Timestamps");
}
