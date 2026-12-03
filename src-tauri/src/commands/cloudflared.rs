//! Cloudflared 隧道 Tauri 命令适配层。
//!
//! 状态与进程管理见 [`crate::runtime::cloudflared`]。

#[cfg(feature = "desktop")]
mod desktop {
    use crate::modules::cloudflared::{CloudflaredConfig, CloudflaredStatus};
    use crate::runtime::cloudflared::CloudflaredState;
    use tauri::State;

    /// 检查cloudflared是否已安装
    #[tauri::command]
    pub async fn cloudflared_check(
        state: State<'_, CloudflaredState>,
    ) -> Result<CloudflaredStatus, String> {
        state.check().await
    }

    /// 安装cloudflared
    #[tauri::command]
    pub async fn cloudflared_install(
        state: State<'_, CloudflaredState>,
    ) -> Result<CloudflaredStatus, String> {
        state.install().await
    }

    /// 启动cloudflared隧道
    #[tauri::command]
    pub async fn cloudflared_start(
        state: State<'_, CloudflaredState>,
        config: CloudflaredConfig,
    ) -> Result<CloudflaredStatus, String> {
        state.start(config).await
    }

    /// 停止cloudflared隧道
    #[tauri::command]
    pub async fn cloudflared_stop(
        state: State<'_, CloudflaredState>,
    ) -> Result<CloudflaredStatus, String> {
        state.stop_or_default().await
    }

    /// 获取cloudflared状态
    #[tauri::command]
    pub async fn cloudflared_get_status(
        state: State<'_, CloudflaredState>,
    ) -> Result<CloudflaredStatus, String> {
        state.status().await
    }
}

#[cfg(feature = "desktop")]
pub use desktop::*;
