pub mod connection;
pub mod export;
pub mod indices;
pub mod ttl;

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Mutex;

use crate::error::AppError;
use crate::es::EsClient;

pub struct AppState {
    client: Mutex<Option<EsClient>>,
    export_cancel: AtomicBool,
    export_active: AtomicBool,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            client: Mutex::new(None),
            export_cancel: AtomicBool::new(false),
            export_active: AtomicBool::new(false),
        }
    }

    pub fn begin_export(&self) -> Result<(), AppError> {
        if self.export_active.swap(true, Ordering::AcqRel) {
            return Err(AppError::msg("已有导出任务正在进行"));
        }
        self.export_cancel.store(false, Ordering::Release);
        Ok(())
    }

    pub fn finish_export(&self) {
        self.export_cancel.store(false, Ordering::Release);
        self.export_active.store(false, Ordering::Release);
    }

    pub fn request_export_cancel(&self) -> bool {
        if !self.export_active.load(Ordering::Acquire) {
            return false;
        }
        self.export_cancel.store(true, Ordering::Release);
        true
    }

    pub fn export_cancel_flag(&self) -> &AtomicBool {
        &self.export_cancel
    }

    pub async fn set_session(&self, client: EsClient) {
        *self.client.lock().await = Some(client);
    }

    pub async fn clear_session(&self) {
        *self.client.lock().await = None;
    }

    pub async fn require_client(&self) -> Result<EsClient, AppError> {
        self.client
            .lock()
            .await
            .clone()
            .ok_or_else(|| AppError::msg("尚未连接到 Elasticsearch"))
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
