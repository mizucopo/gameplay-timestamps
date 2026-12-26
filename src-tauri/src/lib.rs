mod update_commands;
mod update_policy;

mod analysis;
mod autosave;
pub mod credentials;
mod editor;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod preview;
pub mod settings;
mod settings_commands;
mod text_import;
mod thumbnail;

use editor::Editor;
use tauri::{
    AppHandle, Manager, Wry,
    menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem},
};

const QUIT_EDITOR: &str = "quit-editor";

fn editor_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::default(app)?;
    let quit_title = PredefinedMenuItem::quit(app, None)?.text()?;
    // The predefined Quit menu item terminates Cocoa directly. Route it
    // through the same confirmation as the window close button.
    for item in menu.items()? {
        if let MenuItemKind::Submenu(submenu) = item {
            for (position, item) in submenu.items()?.into_iter().enumerate() {
                if let MenuItemKind::Predefined(item) = item
                    && item.text()? == quit_title
                {
                    let quit =
                        MenuItem::with_id(app, QUIT_EDITOR, quit_title, true, Some("CmdOrCtrl+Q"))?;
                    submenu.remove_at(position)?;
                    submenu.insert(&quit, position)?;
                    return Ok(menu);
                }
            }
        }
    }
    Ok(menu)
}

pub fn run() {
    tauri::Builder::default()
        .menu(editor_menu)
        .on_menu_event(|app, event| {
            if event.id() == QUIT_EDITOR
                && let Some(window) = app.get_webview_window("main")
                && let Err(error) = window.close()
            {
                eprintln!("could not request main window close: {error}");
            }
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            app.manage(Editor::default());
            let data = app.path().app_local_data_dir()?;
            app.manage(autosave::Autosave::new(data.clone()));
            analysis::schedule_cleanup(data);
            app.manage(settings::Settings::new(
                app.path().app_config_dir()?,
                app.config().identifier.clone(),
            ));
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            app.manage(preview::Preview::start()?);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            update_commands::check_update,
            update_commands::skip_update,
            update_commands::download_update,
            editor::choose_video,
            editor::save_autosave,
            editor::lookup_game,
            editor::analyze_video,
            editor::timeline_thumbnails,
            editor::timeline_waveform,
            editor::step_frame,
            editor::copy_description,
            editor::save_description,
            text_import::choose_description,
            editor::generate_thumbnail,
            editor::save_thumbnail,
            settings_commands::read_settings,
            settings_commands::check_setting,
            settings_commands::check_gpu_assist,
            settings_commands::update_setting,
            settings_commands::choose_tool,
            settings_commands::plan_autosave_deletion,
            settings_commands::delete_autosaves,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Gameplay Timestamps");
}
