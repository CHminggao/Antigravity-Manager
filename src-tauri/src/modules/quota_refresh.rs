//! 配额刷新编排：Desktop 与 Headless 共用。
//!
//! 原实现位于 `commands/mod.rs` 并直接接收 `tauri::AppHandle`；
//! 现改为通过事件抽象层通知前端，调用方无需携带 UI 句柄。

use crate::runtime::proxy::state::ProxyServiceState;

pub use crate::modules::account::RefreshStats;

/// 刷新所有账号配额 (内部实现)
pub async fn refresh_all_quotas_internal(
    proxy_state: &ProxyServiceState,
    integration: &crate::modules::integration::SystemManager,
) -> Result<RefreshStats, String> {
    let stats = crate::modules::account::refresh_all_quotas_logic().await?;

    // 记录刷新完成时间戳，供后台自动刷新调度器对齐周期 (Fixes #3958)
    crate::modules::auto_refresh::record_refresh_timestamp(chrono::Utc::now().timestamp());

    // 同步到运行中的反代服务（如果已启动，覆盖 instance 与 admin_server）
    for tm in proxy_state.active_token_managers().await {
        let _ = tm.reload_all_accounts().await;
    }

    // 发送全局刷新事件给 UI（Headless 下静默丢弃），并刷新托盘配额状态栏 (Fixes #4048)
    crate::runtime::events::emit_empty("accounts://refreshed");
    integration.update_tray();

    // 经典款配额耗尽自动热切换检查与执行
    let _ = crate::modules::auto_switch::check_and_auto_switch_classic(proxy_state, integration)
        .await;

    Ok(stats)
}
