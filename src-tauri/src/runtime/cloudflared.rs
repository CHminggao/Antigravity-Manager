//! Cloudflared 隧道运行时状态（与 Tauri 无关）。

use crate::modules::cloudflared::{CloudflaredConfig, CloudflaredManager, CloudflaredStatus};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Cloudflared 服务状态管理
#[derive(Clone)]
pub struct CloudflaredState {
    pub manager: Arc<RwLock<Option<CloudflaredManager>>>,
}

impl CloudflaredState {
    pub fn new() -> Self {
        Self {
            manager: Arc::new(RwLock::new(None)),
        }
    }

    /// 确保管理器已初始化
    pub async fn ensure_manager(&self) -> Result<(), String> {
        let mut lock = self.manager.write().await;
        if lock.is_none() {
            let data_dir = crate::modules::account::get_data_dir()?;
            *lock = Some(CloudflaredManager::new(&data_dir));
        }
        Ok(())
    }

    /// 停止隧道（如果已初始化）
    pub async fn stop(&self) -> Result<Option<CloudflaredStatus>, String> {
        let lock = self.manager.read().await;
        if let Some(manager) = lock.as_ref() {
            let status = manager.stop().await?;
            Ok(Some(status))
        } else {
            Ok(None)
        }
    }

    /// 检查是否已安装
    pub async fn check(&self) -> Result<CloudflaredStatus, String> {
        self.ensure_manager().await?;
        let lock = self.manager.read().await;
        match lock.as_ref() {
            Some(manager) => {
                let (installed, version) = manager.check_installed().await;
                Ok(CloudflaredStatus {
                    installed,
                    version,
                    running: false,
                    url: None,
                    error: None,
                })
            }
            None => Err("Manager not initialized".to_string()),
        }
    }

    /// 安装 cloudflared
    pub async fn install(&self) -> Result<CloudflaredStatus, String> {
        self.ensure_manager().await?;
        let lock = self.manager.read().await;
        match lock.as_ref() {
            Some(manager) => manager.install().await,
            None => Err("Manager not initialized".to_string()),
        }
    }

    /// 启动隧道
    pub async fn start(&self, config: CloudflaredConfig) -> Result<CloudflaredStatus, String> {
        self.ensure_manager().await?;
        let lock = self.manager.read().await;
        match lock.as_ref() {
            Some(manager) => manager.start(config).await,
            None => Err("Manager not initialized".to_string()),
        }
    }

    /// 停止隧道（命令语义：未初始化时返回默认状态）
    pub async fn stop_or_default(&self) -> Result<CloudflaredStatus, String> {
        self.ensure_manager().await?;
        let lock = self.manager.read().await;
        match lock.as_ref() {
            Some(manager) => manager.stop().await,
            None => Err("Manager not initialized".to_string()),
        }
    }

    /// 获取状态
    pub async fn status(&self) -> Result<CloudflaredStatus, String> {
        self.ensure_manager().await?;
        let lock = self.manager.read().await;
        match lock.as_ref() {
            Some(manager) => {
                let (installed, version) = manager.check_installed().await;
                let mut status = manager.get_status().await;
                status.installed = installed;
                status.version = version;
                if !installed {
                    status.running = false;
                    status.url = None;
                }
                Ok(status)
            }
            None => Ok(CloudflaredStatus::default()),
        }
    }
}

impl Default for CloudflaredState {
    fn default() -> Self {
        Self::new()
    }
}
