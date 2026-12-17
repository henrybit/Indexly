use tauri::{AppHandle, Emitter, State};

use crate::commands::AppState;
use crate::error::AppError;
use crate::es::{ExportMatch, ExportRequest, ExportResult};

struct ExportGuard<'a> {
    state: &'a AppState,
}

impl Drop for ExportGuard<'_> {
    fn drop(&mut self) {
        self.state.finish_export();
    }
}

#[tauri::command]
pub async fn preview_export(
    state: State<'_, AppState>,
    index_pattern: String,
) -> Result<ExportMatch, AppError> {
    let client = state.require_client().await?;
    client.preview_export(&index_pattern).await
}

#[tauri::command]
pub async fn export_data(
    app: AppHandle,
    state: State<'_, AppState>,
    request: ExportRequest,
) -> Result<ExportResult, AppError> {
    let app_state = &*state;
    app_state.begin_export()?;
    let _guard = ExportGuard { state: app_state };
    let client = app_state.require_client().await?;
    let cancel = app_state.export_cancel_flag();
    client
        .export_data(request, cancel, |progress| {
            let _ = app.emit("export-progress", progress);
        })
        .await
}

#[tauri::command]
pub async fn cancel_export(state: State<'_, AppState>) -> Result<(), AppError> {
    if !state.request_export_cancel() {
        return Err(AppError::msg("当前没有进行中的导出"));
    }
    Ok(())
}
