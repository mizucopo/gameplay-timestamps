use anyhow::{Result, ensure};
use gameplay_timestamps::review::video::GpuStatus;
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::{
    autosave::{Autosave, Deletion},
    editor::{AutosaveDeletionPlan, Editor, Response, background},
    settings::{SettingField, Settings, SettingsView},
};

async fn from_main<T: Send + 'static>(
    window: WebviewWindow,
    operation: impl FnOnce(WebviewWindow) -> Result<T> + Send + 'static,
) -> Response<T> {
    background(window, move |window| {
        ensure!(window.label() == "main", "メイン画面から操作してください");
        operation(window)
    })
    .await
}

#[tauri::command]
pub async fn plan_autosave_deletion(window: WebviewWindow) -> Response<AutosaveDeletionPlan> {
    from_main(window, move |window| {
        window.state::<Editor>().autosave_deletion_plan()
    })
    .await
}

#[tauri::command]
pub async fn delete_autosaves(window: WebviewWindow, video_id: Option<u32>) -> Response<Deletion> {
    from_main(window, move |window| {
        window
            .state::<Editor>()
            .delete_autosaves(&window.state::<Autosave>(), video_id)
    })
    .await
}

#[tauri::command]
pub async fn read_settings(window: WebviewWindow) -> Response<SettingsView> {
    from_main(window, move |window| window.state::<Settings>().read()).await
}

#[tauri::command]
pub async fn check_setting(
    window: WebviewWindow,
    field: SettingField,
    value: Option<String>,
) -> Response<String> {
    from_main(window, move |window| {
        window.state::<Settings>().check(field, value)
    })
    .await
}

#[tauri::command]
pub async fn check_gpu_assist(window: WebviewWindow) -> Response<GpuStatus> {
    from_main(window, move |window| {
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
    from_main(window, move |window| {
        window.state::<Settings>().set(field, value)
    })
    .await
}

#[tauri::command]
pub async fn choose_tool(window: WebviewWindow, field: SettingField) -> Response<Option<String>> {
    from_main(window, move |window| {
        let name = match field {
            SettingField::FfmpegPath => "FFmpeg",
            SettingField::FfprobePath => "ffprobe",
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
