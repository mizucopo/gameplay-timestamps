use anyhow::{Result, ensure};
use gameplay_timestamps::review::video::GpuStatus;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

use crate::{
    autosave::{Autosave, Deletion},
    editor::{AutosaveDeletionPlan, Editor, Response, background},
    settings::{SettingField, Settings, SettingsView},
};

pub const LABEL: &str = "settings";

fn from_settings(window: &WebviewWindow) -> Result<()> {
    ensure!(window.label() == LABEL, "設定画面から操作してください");
    Ok(())
}

fn enable_main(main: &WebviewWindow, enabled: bool) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // Disabling a Cocoa window through set_enabled would open a second sheet.
        main.set_focusable(enabled)
    }
    #[cfg(not(target_os = "macos"))]
    main.set_enabled(enabled)
}

pub fn restore_main(app: &AppHandle) {
    if let Some(main) = app.get_webview_window("main") {
        let _ = enable_main(&main, true);
        let _ = main.set_focus();
        let _ = main.emit("settings-closed", ());
    }
}

fn center_over(window: &WebviewWindow, parent: &WebviewWindow) {
    let (Ok(origin), Ok(parent_size), Ok(size)) = (
        parent.outer_position(),
        parent.outer_size(),
        window.outer_size(),
    ) else {
        return;
    };
    #[cfg(target_os = "macos")]
    let position = {
        // Cocoa uses global points. The hidden child can initially have a different backing scale.
        let (Ok(parent_scale), Ok(scale)) = (parent.scale_factor(), window.scale_factor()) else {
            return;
        };
        let origin = origin.to_logical::<f64>(parent_scale);
        let parent_size = parent_size.to_logical::<f64>(parent_scale);
        let size = size.to_logical::<f64>(scale);
        tauri::LogicalPosition::new(
            origin.x + (parent_size.width - size.width).max(0.0) / 2.0,
            origin.y + (parent_size.height - size.height).max(0.0) / 2.0,
        )
    };
    #[cfg(not(target_os = "macos"))]
    let position = tauri::PhysicalPosition::new(
        origin.x + (parent_size.width.saturating_sub(size.width) / 2) as i32,
        origin.y + (parent_size.height.saturating_sub(size.height) / 2) as i32,
    );
    let _ = window.set_position(position);
}

#[tauri::command]
pub async fn open_settings(main: WebviewWindow) -> Response<()> {
    background(main, move |main| {
        ensure!(main.label() == "main", "メイン画面から設定を開いてください");
        let app = main.app_handle();
        if let Some(window) = app.get_webview_window(LABEL) {
            window.set_focus()?;
            return Ok(());
        }
        let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("settings.html".into()))
            .title("設定")
            .inner_size(570.0, 550.0)
            .min_inner_size(400.0, 340.0)
            .theme(Some(tauri::Theme::Light))
            .parent(&main)?
            .center()
            .minimizable(false)
            .maximizable(false)
            .skip_taskbar(true)
            .visible(false)
            .build()?;
        center_over(&window, &main);
        let displayed = enable_main(&main, false)
            .and_then(|()| window.show())
            .and_then(|()| window.set_focus());
        if let Err(error) = displayed {
            let _ = window.destroy();
            return Err(error.into());
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn plan_autosave_deletion(window: WebviewWindow) -> Response<AutosaveDeletionPlan> {
    background(window, move |window| {
        from_settings(&window)?;
        window.state::<Editor>().autosave_deletion_plan()
    })
    .await
}

#[tauri::command]
pub async fn delete_autosaves(window: WebviewWindow, video_id: Option<u32>) -> Response<Deletion> {
    background(window, move |window| {
        from_settings(&window)?;
        window
            .state::<Editor>()
            .delete_autosaves(&window.state::<Autosave>(), video_id)
    })
    .await
}

#[tauri::command]
pub fn close_settings(window: WebviewWindow) -> Response<()> {
    from_settings(&window).map_err(|error| error.to_string())?;
    window.destroy().map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn read_settings(window: WebviewWindow) -> Response<SettingsView> {
    background(window, move |window| {
        from_settings(&window)?;
        window.state::<Settings>().read()
    })
    .await
}

#[tauri::command]
pub async fn check_gpu_assist(window: WebviewWindow) -> Response<GpuStatus> {
    background(window, move |window| {
        from_settings(&window)?;
        let tools = window.state::<Settings>().video_tools()?;
        window.state::<Editor>().check_gpu_assist(&tools)
    })
    .await
}

#[tauri::command]
pub async fn update_setting(
    window: WebviewWindow,
    field: SettingField,
    value: Option<String>,
) -> Response<()> {
    background(window, move |window| {
        from_settings(&window)?;
        window.state::<Settings>().set(field, value)
    })
    .await
}

#[tauri::command]
pub async fn choose_tool(window: WebviewWindow, field: SettingField) -> Response<Option<String>> {
    background(window, move |window| {
        from_settings(&window)?;
        let name = match field {
            SettingField::FfmpegPath => "FFmpeg",
            SettingField::FfprobePath => "ffprobe",
            SettingField::SearchCommand => "独自検索コマンド",
            _ => anyhow::bail!("実行ファイルの項目を指定してください"),
        };
        let dialog = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title(format!("{name} の実行ファイルを選択"));
        #[cfg(target_os = "windows")]
        let dialog = dialog.add_filter("実行ファイル", &["exe"]);
        let Some(selection) = dialog.blocking_pick_file() else {
            return Ok(None);
        };
        Ok(Some(
            selection
                .into_path()?
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow::anyhow!("実行ファイルのパスを読み取れません"))?,
        ))
    })
    .await
}
