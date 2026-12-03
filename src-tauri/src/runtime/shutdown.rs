//! 优雅关停：等待终止信号后按序停止服务、落盘缓存、关闭数据库。

use crate::runtime::proxy::ProxyServiceState;
use std::sync::Arc;

/// 等待 SIGINT / SIGTERM（Windows 仅 Ctrl-C），返回触发的信号名。
pub async fn wait_for_shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => tokio::select! {
                _ = tokio::signal::ctrl_c() => "SIGINT",
                _ = sigterm.recv() => "SIGTERM",
            },
            Err(err) => {
                tracing::warn!(
                    "Failed to install SIGTERM handler ({}); falling back to SIGINT only",
                    err
                );
                let _ = tokio::signal::ctrl_c().await;
                "SIGINT"
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}

/// 执行关停清理：停止反代与管理服务器，落盘签名缓存。
pub async fn graceful_shutdown(state: &Arc<ProxyServiceState>) {
    tracing::info!("[Shutdown] Stopping proxy and admin servers...");
    state.shutdown().await;

    // 进程退出不会走 Tauri 事件循环，签名缓存同样需要尽力落盘
    crate::proxy::signature_cache::flush_on_exit();
    tracing::info!("[Shutdown] Signature cache flushed. Bye.");
}
