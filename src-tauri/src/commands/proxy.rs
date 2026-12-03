//! 反代服务 Tauri 命令适配层。
//!
//! 状态与生命周期实现见 `crate::runtime::proxy`；本文件只做 `tauri::State`
//! 解包、命令注册，以及桌面端独有的持久化/联动逻辑。

use crate::proxy::monitor::{ProxyRequestLog, ProxyStats};
use crate::proxy::{ProxyConfig, ProxyPoolConfig};
use crate::runtime::proxy::state::{ProxyServiceState, ProxyStatus};
use std::sync::Arc;
#[cfg(feature = "desktop")]
use tauri::State;
#[cfg(test)]
use crate::proxy::monitor::ProxyMonitor;
#[cfg(test)]
use crate::proxy::TokenManager;

pub use crate::runtime::proxy::config_api::{
    EffectiveTimeoutConfig, EffectiveTimeoutSample, FirstByteTimeouts, HubUpdateStatus,
};
pub use crate::runtime::proxy::state::{
    snapshot_proxy_status, AdminServerInstance, ProxyServiceInstance,
};

/// 启动反代服务 (Tauri 命令)
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn start_proxy_service(
    config: ProxyConfig,
    state: State<'_, ProxyServiceState>,
    cf_state: State<'_, crate::runtime::cloudflared::CloudflaredState>,
    app_handle: tauri::AppHandle,
) -> Result<ProxyStatus, String> {
    let result = internal_start_proxy_service(
        config,
        &state,
        crate::modules::integration::SystemManager::Desktop(app_handle),
        Arc::new(cf_state.inner().clone()),
    )
    .await?;

    // [FIX desktop] 对齐 Web/Docker admin_start_proxy_service (#1166):
    // 持久化 auto_start = true，确保重启后自动拉起反代服务
    match crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.auto_start = true;
    }) {
        Ok(_) => tracing::info!("[Desktop] Persisted auto_start=true to gui_config.json"),
        Err(e) => tracing::warn!("[Desktop] Failed to persist auto_start=true: {}", e),
    }

    Ok(result)
}

struct StartingGuard(Arc<AtomicBool>);
impl Drop for StartingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 内部启动反代服务（委托 runtime）
pub async fn internal_start_proxy_service(
    config: ProxyConfig,
    state: &ProxyServiceState,
    integration: crate::modules::integration::SystemManager,
    cloudflared_state: Arc<crate::runtime::cloudflared::CloudflaredState>,
) -> Result<ProxyStatus, String> {
    crate::runtime::proxy::service::internal_start_proxy_service(
        config,
        state,
        integration,
        cloudflared_state,
    )
    .await
}

/// 确保管理服务器正在运行（委托 runtime）
pub async fn ensure_admin_server(
    config: ProxyConfig,
    state: &ProxyServiceState,
    integration: crate::modules::integration::SystemManager,
    cloudflared_state: Arc<crate::runtime::cloudflared::CloudflaredState>,
) -> Result<(), String> {
    crate::runtime::proxy::service::ensure_admin_server(
        config,
        state,
        integration,
        cloudflared_state,
    )
    .await
}

/// 停止反代服务
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn stop_proxy_service(state: State<'_, ProxyServiceState>) -> Result<(), String> {
    let mut instance_lock = state.instance.write().await;

    // 停止 Axum 服务器 (仅逻辑停止，不杀死进程)
    if let Some(instance) = instance_lock.take() {
        instance.token_manager.abort_background_tasks().await;
        instance.axum_server.set_running(false).await;
        // 已移除 instance.axum_server.stop() 调用，防止杀死 Admin Server
    } else {
        let admin_lock = state.admin_server.read().await;
        let stopped_admin = if let Some(admin) = admin_lock.as_ref() {
            let running = *admin.axum_server.is_running.read().await;
            if running {
                admin
                    .axum_server
                    .token_manager
                    .abort_background_tasks()
                    .await;
                admin.axum_server.set_running(false).await;
                true
            } else {
                false
            }
        } else {
            false
        };
        if !stopped_admin {
            return Err("服务未运行".to_string());
        }
    }

    // [FIX desktop] 对齐 Web/Docker admin_stop_proxy_service (#1166):
    // 持久化 auto_start = false，确保重启后不会自动拉起反代服务
    match crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.auto_start = false;
    }) {
        Ok(_) => tracing::info!("[Desktop] Persisted auto_start=false to gui_config.json"),
        Err(e) => tracing::warn!("[Desktop] Failed to persist auto_start=false: {}", e),
    }

    Ok(())
}

/// 优雅关闭无头模式下的反代与管理服务（用于 SIGINT/SIGTERM）。
/// 不修改 `gui_config.json`，仅中止后台任务并释放监听端口。
pub async fn shutdown_headless_service(state: &ProxyServiceState) {
    crate::runtime::proxy::state::shutdown_headless(state).await;
}

/// 获取反代服务状态
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_status(state: State<'_, ProxyServiceState>) -> Result<ProxyStatus, String> {
    Ok(snapshot_proxy_status(&state))
}

/// 获取反代服务统计
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_stats(state: State<'_, ProxyServiceState>) -> Result<ProxyStats, String> {
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        Ok(monitor.get_stats().await)
    } else {
        Ok(ProxyStats::default())
    }
}

/// 获取反代请求日志
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs(
    state: State<'_, ProxyServiceState>,
    limit: Option<usize>,
) -> Result<Vec<ProxyRequestLog>, String> {
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        Ok(monitor.get_logs(limit.unwrap_or(100)).await)
    } else {
        Ok(Vec::new())
    }
}

/// 设置监控开启状态
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn set_proxy_monitor_enabled(
    state: State<'_, ProxyServiceState>,
    enabled: bool,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    crate::modules::config::update_app_config_if(|cfg| {
        if cfg.proxy.enable_logging != enabled {
            cfg.proxy.enable_logging = enabled;
            true
        } else {
            false
        }
    })?;
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        monitor.set_enabled(enabled);
    }
    Ok(())
}

/// 设置捕获健康检查日志状态
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn set_proxy_capture_health_logs(
    state: State<'_, ProxyServiceState>,
    enabled: bool,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    crate::modules::config::update_app_config_if(|cfg| {
        if cfg.proxy.capture_health_logs != enabled {
            cfg.proxy.capture_health_logs = enabled;
            true
        } else {
            false
        }
    })?;
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        monitor.set_capture_health_logs(enabled);
    }
    Ok(())
}

/// 清除反代请求日志
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_proxy_logs(state: State<'_, ProxyServiceState>) -> Result<(), String> {
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        monitor.clear().await;
    } else {
        tokio::task::spawn_blocking(|| {
            if let Err(e) = crate::modules::proxy_db::clear_logs() {
                tracing::error!("Failed to clear logs in DB: {}", e);
            }
        })
        .await
        .map_err(|e| format!("Spawn blocking failed: {}", e))?;
    }
    Ok(())
}

/// 清空所有思考块缓存与持久化数据 (包含 RAM 内存滑动窗口与 SQLite 数据库，但不删除任何请求日志)
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_thinking_store() -> Result<usize, String> {
    // 1. 清空内存中 ThinkingStore 实例与 SignatureCache
    crate::proxy::thinking_store::ThinkingStore::global().clear();
    crate::proxy::SignatureCache::global().clear();

    // 2. 清空 SQLite 数据库中所有的 thinking_records 与 thinking_sessions
    tokio::task::spawn_blocking(crate::modules::proxy_db::clear_all_thinking_data)
        .await
        .map_err(|e| format!("Spawn blocking failed: {}", e))?
}

/// 签名缓存统计：环境预设 + L1/L2 命中、队列丢弃、pending 删除数。
#[cfg(feature = "desktop")]
#[tauri::command]
pub fn get_signature_cache_stats() -> serde_json::Value {
    serde_json::json!({
        "profile": crate::proxy::cache_profile(),
        "stats": crate::proxy::signature_cache::signature_cache_stats(),
        "thinking": crate::proxy::thinking_store::thinking_store_stats(),
    })
}

/// 仅清空签名缓存（L1 + 工具签名 SQLite），不触碰思考块与请求日志。
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_signature_cache() -> Result<usize, String> {
    tokio::task::spawn_blocking(|| {
        let before = crate::proxy::signature_cache::signature_cache_stats().l1_entries;
        crate::proxy::SignatureCache::global().clear();
        before
    })
    .await
    .map_err(|e| format!("Spawn blocking failed: {}", e))
}

/// 获取当前思考块存储的记录总数
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_thinking_store_count() -> Result<usize, String> {
    tokio::task::spawn_blocking(crate::modules::proxy_db::get_thinking_records_count)
        .await
        .map_err(|e| format!("Spawn blocking failed: {}", e))?
}

/// 获取反代请求日志 (分页)
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs_paginated(
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<Vec<ProxyRequestLog>, String> {
    crate::modules::proxy_db::get_logs_summary(limit.unwrap_or(20), offset.unwrap_or(0))
}

/// 获取单条日志的完整详情
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_log_detail(
    log_id: Option<String>,
    #[allow(non_snake_case)] logId: Option<String>,
) -> Result<ProxyRequestLog, String> {
    let id = log_id
        .or(logId)
        .ok_or_else(|| "Missing log_id parameter".to_string())?;
    crate::modules::proxy_db::get_log_detail(&id)
}

/// 获取日志总数
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs_count() -> Result<u64, String> {
    crate::modules::proxy_db::get_logs_count()
}

/// 导出所有日志到指定文件
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn export_proxy_logs(file_path: String) -> Result<usize, String> {
    let logs = crate::modules::proxy_db::get_all_logs_for_export()?;
    let count = logs.len();

    let json = serde_json::to_string_pretty(&logs)
        .map_err(|e| format!("Failed to serialize logs: {}", e))?;

    std::fs::write(&file_path, json).map_err(|e| format!("Failed to write file: {}", e))?;

    Ok(count)
}

/// 导出指定的日志JSON到文件
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn export_proxy_logs_json(file_path: String, json_data: String) -> Result<usize, String> {
    // Parse to count items
    let logs: Vec<serde_json::Value> =
        serde_json::from_str(&json_data).map_err(|e| format!("Failed to parse JSON: {}", e))?;
    let count = logs.len();

    // Pretty print
    let pretty_json =
        serde_json::to_string_pretty(&logs).map_err(|e| format!("Failed to serialize: {}", e))?;

    std::fs::write(&file_path, pretty_json).map_err(|e| format!("Failed to write file: {}", e))?;

    Ok(count)
}

/// 获取带搜索条件的日志数量
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs_count_filtered(
    filter: String,
    errors_only: bool,
) -> Result<u64, String> {
    crate::modules::proxy_db::get_logs_count_filtered(&filter, errors_only)
}

/// 获取带搜索条件的分页日志
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs_filtered(
    filter: String,
    errors_only: bool,
    limit: usize,
    offset: usize,
) -> Result<Vec<crate::proxy::monitor::ProxyRequestLog>, String> {
    crate::modules::proxy_db::get_logs_filtered(&filter, errors_only, limit, offset)
}

/// 生成 API Key
#[cfg(feature = "desktop")]
#[tauri::command]
pub fn generate_api_key() -> String {
    format!("sk-{}", uuid::Uuid::new_v4().simple())
}

/// 重新加载账号（当主应用添加/删除账号时调用）
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn reload_proxy_accounts(state: State<'_, ProxyServiceState>) -> Result<usize, String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }

    let mut latest_count = 0usize;
    for tm in managers {
        // [FIX #820] Clear stale session bindings before reloading accounts
        // This ensures that after switching accounts in the UI, API requests
        // won't be routed to the previously bound (wrong) account
        tm.clear_all_sessions();
        latest_count = tm
            .load_accounts()
            .await
            .map_err(|e| format!("重新加载账号失败: {}", e))?;
    }
    Ok(latest_count)
}

/// 更新模型映射表 (热更新)
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn update_model_mapping(
    config: ProxyConfig,
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    let saved = crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.custom_mapping = config.custom_mapping;
        app_config.proxy.custom_mapping_expose = config.custom_mapping_expose;
    })?;
    for server in state.active_axum_servers().await {
        server.update_mapping(&saved.proxy).await;
        tracing::debug!("后端服务已接收全量模型映射配置");
    }

    Ok(())
}

/// 获取当前调度配置
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_scheduling_config(
    state: State<'_, ProxyServiceState>,
) -> Result<crate::proxy::sticky_config::StickySessionConfig, String> {
    if let Some(server) = state.primary_axum_server().await {
        Ok(server.token_manager.get_sticky_config().await)
    } else {
        Ok(crate::proxy::sticky_config::StickySessionConfig::default())
    }
}

/// 更新调度配置
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn update_proxy_scheduling_config(
    state: State<'_, ProxyServiceState>,
    config: crate::proxy::sticky_config::StickySessionConfig,
) -> Result<(), String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行，无法更新实时配置".to_string());
    }
    for tm in managers {
        tm.update_sticky_config(config.clone()).await;
    }
    Ok(())
}

/// 清除所有会话粘性绑定
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_proxy_session_bindings(
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }
    for tm in managers {
        tm.clear_all_sessions();
    }
    Ok(())
}

// ===== [FIX #820] 固定账号模式命令 =====

/// 设置优先使用的账号（固定账号模式）
/// 传入 account_id 启用固定模式，传入 null/空字符串恢复轮询模式
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn set_preferred_account(
    state: State<'_, ProxyServiceState>,
    account_id: Option<String>,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }

    // 过滤空字符串为 None
    let cleaned_id = account_id.filter(|s| !s.trim().is_empty());

    // 1. 先持久化到配置文件，避免写盘失败导致内存状态与磁盘不一致
    let persisted_id = cleaned_id.clone();
    crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.preferred_account_id = persisted_id;
    })
    .map_err(|e| format!("保存配置失败: {}", e))?;

    // 2. 更新内存状态
    for tm in managers {
        tm.set_preferred_account(cleaned_id.clone()).await;
    }

    if let Some(ref id) = cleaned_id {
        tracing::info!(
            "🔒 [FIX #820] Fixed account mode enabled and persisted: {}",
            id
        );
    } else {
        tracing::info!("🔄 [FIX #820] Round-robin mode enabled and persisted");
    }

    Ok(())
}

/// 获取当前优先使用的账号ID
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_preferred_account(
    state: State<'_, ProxyServiceState>,
) -> Result<Option<String>, String> {
    if let Some(server) = state.primary_axum_server().await {
        Ok(server.token_manager.get_preferred_account().await)
    } else {
        Ok(None)
    }
}

/// 清除指定账号的限流记录
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_proxy_rate_limit(
    state: State<'_, ProxyServiceState>,
    account_id: String,
) -> Result<bool, String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }
    let mut cleared = false;
    for tm in managers {
        if tm.clear_rate_limit(&account_id) {
            cleared = true;
        }
    }
    Ok(cleared)
}

/// 清除所有限流记录
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_all_proxy_rate_limits(
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }
    for tm in managers {
        tm.clear_all_rate_limits();
    }
    Ok(())
}

/// 触发所有代理的健康检查，并返回更新后的配置
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn check_proxy_health(
    state: State<'_, ProxyServiceState>,
) -> Result<ProxyPoolConfig, String> {
    if let Some(server) = state.primary_axum_server().await {
        let pool_state = server.proxy_pool_state.clone();
        let manager = crate::proxy::proxy_pool::ProxyPoolManager::new(pool_state.clone());

        manager.health_check().await?;

        // Return the updated config from memory
        let config = pool_state.read().await;
        Ok(config.clone())
    } else {
        Err("服务未运行".to_string())
    }
}

/// 获取当前内存中的代理池状态（若反代未运行，回退读取已保存的磁盘配置）
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_pool_config(
    state: State<'_, ProxyServiceState>,
) -> Result<ProxyPoolConfig, String> {
    if let Some(server) = state.primary_axum_server().await {
        let config = server.proxy_pool_state.read().await;
        Ok(config.clone())
    } else {
        crate::modules::config::load_app_config()
            .map(|c| c.proxy.proxy_pool)
            .map_err(|e| format!("加载代理池配置失败: {}", e))
    }
}

/// 获取日志数据库占用的磁盘大小 (字节)
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_db_disk_size() -> Result<u64, String> {
    crate::modules::proxy_db::get_proxy_db_disk_bytes()
}

/// 测试模型连通性与预热检测
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn test_model_connectivity(
    state: State<'_, ProxyServiceState>,
    model: String,
    target_account_id: Option<String>,
) -> Result<crate::proxy::handlers::warmup::WarmupResponse, String> {
    let port = if let Some(server) = state.primary_axum_server().await {
        if *server.is_running.read().await {
            server.port
        } else {
            return Err("反代服务未运行，请先在代理页面启动反代服务".to_string());
        }
    } else {
        return Err("反代服务未运行，请先在代理页面启动反代服务".to_string());
    };

    let accounts = crate::modules::account::list_accounts().unwrap_or_default();

    let (chosen_account, token, pid) = if let Some(acc_id) = target_account_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        let acc = accounts
            .iter()
            .find(|a| a.id == acc_id)
            .cloned()
            .ok_or_else(|| "未找到指定的账号".to_string())?;
        let (t, p) = crate::modules::quota::get_valid_token_for_warmup(&acc).await?;
        (acc, t, p)
    } else {
        // 自动调度探活严格遵循反代启用状态，避免已禁用账号在“自动调度”下仍返回 200
        let probe = crate::modules::probe::pick_auto_probe_account(&accounts, &model, false)
            .await
            .map_err(|e| e.to_string())?;
        (probe.account, probe.access_token, probe.project_id)
    };

    let warmup_url = format!("http://127.0.0.1:{}/internal/warmup", port);
    let body = serde_json::json!({
        "email": chosen_account.email,
        "model": model,
        "access_token": token,
        "project_id": pid,
        "account_id": chosen_account.id,
        "probe_intent": true
    });

    let client = rquest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .no_proxy()
        .build()
        .map_err(|e| format!("创建客户端失败: {}", e))?;

    let resp = client
        .post(&warmup_url)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("发送预热检测请求失败: {}", e))?;

    let result = resp
        .json::<crate::proxy::handlers::warmup::WarmupResponse>()
        .await
        .map_err(|e| format!("解析预热检测结果失败: {}", e))?;

    Ok(result)
}

// ---------------------------------------------------------------------------
// Hub 指纹 / 超时诊断命令（业务实现见 runtime::proxy::config_api）
// ---------------------------------------------------------------------------

/// 获取当前生效的官方 Hub 指纹信息
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_hub_fingerprint() -> Result<crate::modules::hub_version::HubFingerprint, String> {
    crate::runtime::proxy::config_api::get_hub_fingerprint()
}

/// 官方 Hub 版本更新提示（仅提示，不改变出站指纹）
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn check_hub_update() -> HubUpdateStatus {
    crate::runtime::proxy::config_api::check_hub_update().await
}

/// 强制探测官方远程更新源并返回最新 Hub 指纹信息
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn detect_remote_hub_fingerprint(
    custom_version: Option<String>,
    custom_cl: Option<String>,
    hub_platform: Option<String>,
) -> Result<crate::modules::hub_version::HubFingerprint, String> {
    Ok(crate::runtime::proxy::config_api::detect_remote_hub_fingerprint(
        custom_version,
        custom_cl,
        hub_platform,
    )
    .await)
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub fn get_effective_timeout_config() -> EffectiveTimeoutConfig {
    crate::runtime::proxy::config_api::get_effective_timeout_config()
}

#[cfg(feature = "desktop")]
#[tauri::command]
pub fn get_effective_first_byte_timeouts() -> FirstByteTimeouts {
    crate::runtime::proxy::config_api::get_effective_first_byte_timeouts()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_service_state_helpers_cover_admin_only_and_deduplicate() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let temp_dir =
            std::env::temp_dir().join(format!("abv_proxy_state_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mut config = ProxyConfig::default();
        config.port = port;
        let tm = Arc::new(TokenManager::new(temp_dir.clone()));
        let monitor = Arc::new(ProxyMonitor::new_for_test(16));
        let (axum_server, server_handle) = crate::proxy::AxumServer::start(
            "127.0.0.1".to_string(),
            port,
            tm.clone(),
            config.custom_mapping.clone(),
            config.request_timeout,
            config.upstream_proxy.clone(),
            config.user_agent_override.clone(),
            crate::proxy::ProxySecurityConfig::from_proxy_config(&config),
            monitor,
            config.experimental.clone(),
            config.debug_logging.clone(),
            crate::modules::integration::SystemManager::Headless,
            Arc::new(crate::runtime::cloudflared::CloudflaredState::new()),
            config.proxy_pool.clone(),
            config.only_raw_quota_models,
            config.image_scheduler.clone(),
            config.text_scheduler,
        )
        .await
        .expect("AxumServer::start on ephemeral port");

        let state = ProxyServiceState::new();
        {
            let mut admin_lock = state.admin_server.write().await;
            *admin_lock = Some(AdminServerInstance {
                axum_server: axum_server.clone(),
                server_handle,
            });
        }

        // 1. admin_server present but is_running=false, instance=None
        assert!(!snapshot_proxy_status(&state).running);
        assert_eq!(state.active_token_managers().await.len(), 1);
        assert!(state.primary_axum_server().await.is_some());

        // 2. Web/Headless starts service via admin_server while instance stays None
        axum_server.set_running(true).await;
        let status = snapshot_proxy_status(&state);
        assert!(status.running);
        assert_eq!(status.port, port);
        assert_eq!(status.active_accounts, 0);

        // 3. When instance shares the same TokenManager (including 0-account startup),
        // helpers deduplicate to 1 manager and keep running=true with active_accounts=0.
        {
            let mut inst_lock = state.instance.write().await;
            *inst_lock = Some(ProxyServiceInstance {
                config: config.clone(),
                token_manager: tm.clone(),
                axum_server: axum_server.clone(),
            });
        }
        assert_eq!(state.active_token_managers().await.len(), 1);
        let status_with_inst = snapshot_proxy_status(&state);
        assert!(status_with_inst.running);
        assert_eq!(status_with_inst.active_accounts, 0);

        if let Some(admin) = state.admin_server.write().await.take() {
            admin.stop().await;
        }
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn ensure_admin_server_rebinds_when_port_changes() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let prev_data_dir = std::env::var("ABV_DATA_DIR").ok();
        let temp_dir =
            std::env::temp_dir().join(format!("abv_admin_rebind_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::env::set_var("ABV_DATA_DIR", &temp_dir);

        let l1 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port1 = l1.local_addr().unwrap().port();
        drop(l1);

        let l2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port2 = l2.local_addr().unwrap().port();
        drop(l2);

        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();

        let state = ProxyServiceState::new();
        let cf_state = Arc::new(crate::runtime::cloudflared::CloudflaredState::new());

        let mut cfg = ProxyConfig::default();
        cfg.port = port1;
        ensure_admin_server(
            cfg.clone(),
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state.clone(),
        )
        .await
        .expect("start admin server on port1");

        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port1))
            .await
            .is_ok());

        // Failed rebind onto occupied port must preserve existing server on port1
        cfg.port = occupied_port;
        let failed_rebind = ensure_admin_server(
            cfg.clone(),
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state.clone(),
        )
        .await;
        assert!(failed_rebind.is_err());
        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port1))
                .await
                .is_ok(),
            "old listener must remain reachable after failed rebind"
        );
        drop(occupied);

        // Rebind to port2
        cfg.port = port2;
        ensure_admin_server(
            cfg,
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state,
        )
        .await
        .expect("rebind admin server to port2");

        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port2))
                .await
                .is_ok(),
            "new port2 must accept connections"
        );
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port1)).is_ok(),
            "old port1 must be released after rebind"
        );

        let admin_opt = state.admin_server.write().await.take();
        if let Some(admin) = admin_opt {
            admin.stop().await;
        }

        if let Some(prev) = prev_data_dir {
            std::env::set_var("ABV_DATA_DIR", prev);
        } else {
            std::env::remove_var("ABV_DATA_DIR");
        }
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn test_shutdown_headless_service_does_not_mutate_auto_start() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        struct EnvRestore(Option<String>, std::path::PathBuf);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                if let Some(ref prev) = self.0 {
                    std::env::set_var("ABV_DATA_DIR", prev);
                } else {
                    std::env::remove_var("ABV_DATA_DIR");
                }
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let prev_data_dir = std::env::var("ABV_DATA_DIR").ok();
        let temp_dir = std::env::temp_dir().join(format!(
            "ag_headless_shutdown_test_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.proxy.auto_start = true;
        // Seed gui_config.json BEFORE publishing temp_dir via ABV_DATA_DIR so no concurrent
        // reader can observe an empty data dir and initialize default auto_start=false.
        std::fs::write(
            temp_dir.join("gui_config.json"),
            serde_json::to_string_pretty(&app_cfg).expect("serialize seeded config"),
        )
        .expect("write seeded config");
        let _restore = EnvRestore(prev_data_dir, temp_dir.clone());
        std::env::set_var("ABV_DATA_DIR", &temp_dir);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mut cfg = ProxyConfig::default();
        cfg.port = port;
        cfg.allow_lan_access = false;

        let state = ProxyServiceState::new();
        let cf_state = Arc::new(crate::runtime::cloudflared::CloudflaredState::new());
        ensure_admin_server(
            cfg.clone(),
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state,
        )
        .await
        .expect("start admin server");

        // Populate state.instance (matching internal_start_proxy_service) so shutdown_headless_service
        // exercises both the instance_opt and admin_opt teardown paths.
        let axum_server = {
            let admin_lock = state.admin_server.read().await;
            admin_lock.as_ref().unwrap().axum_server.clone()
        };
        axum_server.set_running(true).await;
        {
            let mut instance_lock = state.instance.write().await;
            *instance_lock = Some(ProxyServiceInstance {
                config: cfg,
                token_manager: axum_server.token_manager.clone(),
                axum_server: axum_server.clone(),
            });
        }
        assert!(state.instance.read().await.is_some());
        assert!(*axum_server.is_running.read().await);

        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok(),
            "listener should accept connections before shutdown"
        );

        shutdown_headless_service(&state).await;

        assert!(state.admin_server.read().await.is_none());
        assert!(state.instance.read().await.is_none());
        assert!(
            !*axum_server.is_running.read().await,
            "shutdown_headless_service must mark axum_server as not running"
        );
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "listener port must be released after headless shutdown"
        );
        let after_cfg = crate::modules::config::load_app_config().expect("reload config");
        assert!(
            after_cfg.proxy.auto_start,
            "shutdown_headless_service must not overwrite auto_start in gui_config.json"
        );
    }
}
