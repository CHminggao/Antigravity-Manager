//! 反代服务 Tauri 命令适配层。
//!
//! 业务实现见 `crate::runtime::proxy`（状态、启动/停止、配置快照）；
//! 本文件只做 `tauri::State` 解包与命令注册。

#[cfg(feature = "desktop")]
use crate::proxy::monitor::{ProxyRequestLog, ProxyStats};
#[cfg(feature = "desktop")]
use crate::proxy::{ProxyConfig, ProxyPoolConfig};
use crate::runtime::proxy::state::{ProxyServiceState, ProxyStatus};
#[cfg(feature = "desktop")]
use tauri::State;

pub use crate::runtime::proxy::config_api::{
    get_effective_first_byte_timeouts, get_effective_timeout_config, get_hub_fingerprint,
    EffectiveTimeoutConfig, FirstByteTimeouts, HubUpdateStatus,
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
    let result = crate::runtime::proxy::service::internal_start_proxy_service(
        config,
        &state,
        crate::modules::integration::SystemManager::Desktop(app_handle),
        std::sync::Arc::new(cf_state.inner().clone()),
    )
    .await?;

    // [FIX desktop] 对齐 Web/Docker admin_start_proxy_service (#1166):
    // 持久化 auto_start = true，确保重启后自动拉起反代服务
    if let Ok(mut app_config) = crate::modules::config::load_app_config() {
        app_config.proxy.auto_start = true;
        if let Err(e) = crate::modules::config::save_app_config(&app_config) {
            tracing::warn!("[Desktop] Failed to persist auto_start=true: {}", e);
        } else {
            tracing::info!("[Desktop] Persisted auto_start=true to gui_config.json");
        }
    }

    Ok(result)
}

/// 停止反代服务
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn stop_proxy_service(state: State<'_, ProxyServiceState>) -> Result<(), String> {
    crate::runtime::proxy::state::stop_proxy_service(&state).await
}

pub(crate) fn snapshot_proxy_status(state: &ProxyServiceState) -> ProxyStatus {
    crate::runtime::proxy::state::snapshot_proxy_status(state)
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
    Ok(state.stats().await)
}

/// 获取反代请求日志
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs(
    state: State<'_, ProxyServiceState>,
    limit: Option<usize>,
) -> Result<Vec<ProxyRequestLog>, String> {
    Ok(state.recent_logs(limit.unwrap_or(100)).await)
}

/// 设置监控开启状态
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn set_proxy_monitor_enabled(
    state: State<'_, ProxyServiceState>,
    enabled: bool,
) -> Result<(), String> {
    if let Some(monitor) = state.monitor.read().await.as_ref() {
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
    if let Some(monitor) = state.monitor.read().await.as_ref() {
        monitor.set_capture_health_logs(enabled);
    }
    Ok(())
}

/// 清除反代请求日志
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_proxy_logs(state: State<'_, ProxyServiceState>) -> Result<(), String> {
    if let Some(monitor) = state.monitor.read().await.as_ref() {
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

/// 获取思考块存储条数
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_thinking_store_count() -> Result<usize, String> {
    tokio::task::spawn_blocking(crate::modules::proxy_db::get_thinking_records_count)
        .await
        .map_err(|e| format!("Spawn blocking failed: {}", e))?
}

/// 获取分页日志（摘要）
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs_paginated(
    limit: usize,
    offset: usize,
) -> Result<Vec<ProxyRequestLog>, String> {
    crate::modules::proxy_db::get_logs_summary(limit, offset)
}

/// 获取单条日志详情
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_log_detail(id: String) -> Result<ProxyRequestLog, String> {
    crate::modules::proxy_db::get_log_detail(&id)
}

/// 获取日志总数
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_logs_count() -> Result<u64, String> {
    crate::modules::proxy_db::get_logs_count()
}

/// 导出日志到文件（JSON）
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn export_proxy_logs(file_path: String) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || {
        let logs = crate::modules::proxy_db::get_all_logs_for_export()?;
        let count = logs.len();
        let json = serde_json::to_string_pretty(&logs)
            .map_err(|e| format!("序列化日志失败: {}", e))?;
        std::fs::write(&file_path, json).map_err(|e| format!("写入导出文件失败: {}", e))?;
        Ok(count)
    })
    .await
    .map_err(|e| format!("Spawn blocking failed: {}", e))?
}

/// 导出前端已过滤的日志 JSON 到文件
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn export_proxy_logs_json(file_path: String, json_data: String) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || {
        let value: serde_json::Value = serde_json::from_str(&json_data)
            .map_err(|e| format!("解析待导出数据失败: {}", e))?;
        let count = value.as_array().map(|a| a.len()).unwrap_or(0);
        std::fs::write(&file_path, json_data).map_err(|e| format!("写入导出文件失败: {}", e))?;
        Ok(count)
    })
    .await
    .map_err(|e| format!("Spawn blocking failed: {}", e))?
}

/// 获取带搜索条件的日志总数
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
) -> Result<Vec<ProxyRequestLog>, String> {
    crate::modules::proxy_db::get_logs_filtered(&filter, errors_only, limit, offset)
}

/// 生成 API Key
#[cfg(feature = "desktop")]
#[tauri::command]
pub fn generate_api_key() -> String {
    crate::runtime::proxy::state::generate_api_key()
}

/// 重新加载账号（当主应用添加/删除账号时调用）
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn reload_proxy_accounts(state: State<'_, ProxyServiceState>) -> Result<usize, String> {
    crate::runtime::proxy::state::reload_proxy_accounts(&state).await
}

/// 更新模型映射表 (热更新)
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn update_model_mapping(
    config: ProxyConfig,
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    // 1. 如果服务正在运行，立即同步所有活跃服务器实例的内存映射
    for server in state.active_axum_servers().await {
        server.update_mapping(&config).await;
        tracing::debug!("后端服务已接收全量模型映射配置");
    }

    // 2. 无论是否运行，都保存到全局配置持久化
    let mut app_config = crate::modules::config::load_app_config()?;
    app_config.proxy.custom_mapping = config.custom_mapping;
    crate::modules::config::save_app_config(&app_config)?;

    Ok(())
}

/// 获取反代调度配置
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_scheduling_config(
    state: State<'_, ProxyServiceState>,
) -> Result<crate::proxy::StickySessionConfig, String> {
    crate::runtime::proxy::state::get_scheduling_config(&state).await
}

/// 更新反代调度配置
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn update_proxy_scheduling_config(
    config: crate::proxy::StickySessionConfig,
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    crate::runtime::proxy::state::update_scheduling_config(&state, config).await
}

/// 清除会话绑定
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_proxy_session_bindings(
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    crate::runtime::proxy::state::clear_session_bindings(&state).await
}

/// 设置固定账号
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn set_preferred_account(
    account_id: Option<String>,
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    crate::runtime::proxy::state::set_preferred_account(&state, account_id).await
}

/// 获取固定账号
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_preferred_account(
    state: State<'_, ProxyServiceState>,
) -> Result<Option<String>, String> {
    crate::runtime::proxy::state::get_preferred_account(&state).await
}

/// 清除单账号限流
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_proxy_rate_limit(
    account_id: String,
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    crate::runtime::proxy::state::clear_rate_limit(&state, &account_id).await
}

/// 清除全部限流
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn clear_all_proxy_rate_limits(
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    crate::runtime::proxy::state::clear_all_rate_limits(&state).await
}

/// 触发所有代理的健康检查，并返回更新后的配置
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn check_proxy_health(
    state: State<'_, ProxyServiceState>,
) -> Result<ProxyPoolConfig, String> {
    crate::runtime::proxy::state::check_proxy_health(&state).await
}

/// 获取当前内存中的代理池状态
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_proxy_pool_config(
    state: State<'_, ProxyServiceState>,
) -> Result<ProxyPoolConfig, String> {
    crate::runtime::proxy::state::proxy_pool_config(&state).await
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
    crate::runtime::proxy::state::test_model_connectivity(&state, &model, target_account_id).await
}

/// 官方 Hub 版本更新提示（仅提示，**不改变**出站指纹）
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
) -> Result<crate::modules::hub_version::HubFingerprint, String> {
    Ok(crate::runtime::proxy::config_api::detect_remote_hub_fingerprint(
        custom_version,
        custom_cl,
    )
    .await)
}
