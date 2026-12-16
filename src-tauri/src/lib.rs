#[cfg(target_os = "linux")]
mod appimage;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod update_commands;
pub mod update_policy;

mod autosave;
pub mod credentials;
mod editor;
#[cfg(target_os = "linux")]
mod preview;
pub mod settings;
mod settings_window;
mod text_import;
mod thumbnail;

use editor::Editor;
use tauri::{
    AppHandle, Manager, WindowEvent, Wry,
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
    let builder = tauri::Builder::default()
        .menu(editor_menu)
        .on_menu_event(|app, event| {
            if event.id() == QUIT_EDITOR
                && let Some(window) = app
                    .get_webview_window(settings_window::LABEL)
                    .or_else(|| app.get_webview_window("main"))
                && let Err(error) = window.close()
            {
                eprintln!("could not request main window close: {error}");
            }
        })
        .on_window_event(|window, event| {
            if window.label() == settings_window::LABEL && matches!(event, WindowEvent::Destroyed) {
                settings_window::restore_main(window.app_handle());
            }
            if window.label() == "main"
                && let WindowEvent::CloseRequested { api, .. } = event
                && let Some(settings) = window
                    .app_handle()
                    .get_webview_window(settings_window::LABEL)
            {
                api.prevent_close();
                let _ = settings.set_focus();
            }
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            app.manage(Editor::default());
            app.manage(autosave::Autosave::new(app.path().app_local_data_dir()?));
            app.manage(settings::Settings::new(
                app.path().app_config_dir()?,
                app.config().identifier.clone(),
            ));
            #[cfg(target_os = "linux")]
            app.manage(preview::Preview::start()?);
            Ok(())
        })
        .manage(update_policy::UpdateGate::default());
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    builder
        .invoke_handler(tauri::generate_handler![
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            update_commands::should_offer_update,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            update_commands::skip_update,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            update_commands::download_update,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            update_commands::install_update,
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
            settings_window::open_settings,
            settings_window::close_settings,
            settings_window::read_settings,
            settings_window::check_gpu_assist,
            settings_window::update_setting,
            settings_window::choose_tool,
            settings_window::plan_autosave_deletion,
            settings_window::delete_autosaves,
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Gameplay Timestamps");
}
