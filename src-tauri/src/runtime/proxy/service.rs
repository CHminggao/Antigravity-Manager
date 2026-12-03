//! 反代服务启动 / 停止 / 管理服务器常驻逻辑。
//!
//! 全部为纯 Tokio 实现，Desktop 与 Headless 共用同一份实现；
//! Desktop 侧只在 `commands/proxy.rs` 保留 `#[tauri::command]` 适配器。

use super::state::{AdminServerInstance, ProxyServiceInstance, ProxyServiceState, ProxyStatus};
use crate::modules::integration::SystemManager;
use crate::proxy::monitor::ProxyMonitor;
use crate::proxy::{ProxyConfig, TokenManager};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// 确保启动过程中无论成功或失败都会复位 `starting` 标志
struct StartingGuard(Arc<std::sync::atomic::AtomicBool>);
impl Drop for StartingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 取得（必要时创建）全局监控器
async fn ensure_monitor(state: &ProxyServiceState, integration: &SystemManager) -> Arc<ProxyMonitor> {
    let mut monitor_lock = state.monitor.write().await;
    if monitor_lock.is_none() {
        let monitor = Arc::new(ProxyMonitor::new(1000));
        crate::proxy::monitor::register_global_monitor(&monitor);
        *monitor_lock = Some(monitor);
    }
    let monitor = monitor_lock.as_ref().unwrap().clone();
    drop(monitor_lock);
    // Desktop 的日志事件由 events 抽象层转发，这里只需保证接收端已就绪
    let _ = integration;
    monitor
}

/// 内部启动反代服务逻辑（Desktop / Headless 共用）
pub async fn internal_start_proxy_service(
    config: ProxyConfig,
    state: &ProxyServiceState,
    integration: SystemManager,
    cloudflared_state: Arc<crate::runtime::cloudflared::CloudflaredState>,
) -> Result<ProxyStatus, String> {
    // 1. 检查状态并加锁
    {
        let instance_lock = state.instance.read().await;
        if instance_lock.is_some() {
            return Err("服务已在运行中".to_string());
        }
    }

    // 2. 检查是否正在启动中 (防止死锁 & 并发启动)
    if state
        .starting
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("服务正在启动中，请稍候...".to_string());
    }

    // 使用自定义 Drop guard 确保无论成功失败都会重置 starting 状态
    let _starting_guard = StartingGuard(state.starting.clone());

    // Ensure monitor exists
    let monitor = ensure_monitor(state, &integration).await;
    monitor.set_enabled(config.enable_logging);
    monitor.set_capture_health_logs(config.capture_health_logs);

    // 檢查並啟動管理服務器（如果尚未運行）
    ensure_admin_server(
        config.clone(),
        state,
        integration.clone(),
        cloudflared_state.clone(),
    )
    .await?;

    // 2. [FIX] 复用管理服务器的 Token 管理器 (单实例，解决热更新同步问题)
    let token_manager = {
        let admin_lock = state.admin_server.read().await;
        admin_lock
            .as_ref()
            .unwrap()
            .axum_server
            .token_manager
            .clone()
    };

    // 同步配置到运行中的 TokenManager
    token_manager.start_auto_cleanup().await;
    token_manager
        .update_sticky_config(config.scheduling.clone())
        .await;

    // [NEW] 加载熔断配置 (从主配置加载)
    let app_config = crate::modules::config::load_app_config()
        .unwrap_or_else(|_| crate::models::AppConfig::new());
    token_manager
        .update_circuit_breaker_config(app_config.circuit_breaker)
        .await;

    // 🆕 [FIX #820] 恢复固定账号模式设置
    if let Some(ref account_id) = config.preferred_account_id {
        token_manager
            .set_preferred_account(Some(account_id.clone()))
            .await;
        tracing::info!("🔒 [FIX #820] Fixed account mode restored: {}", account_id);
    }

    // 3. 加載賬號（即使当前 0 个启用账号也完成反代状态与实例初始化，
    // 避免后续在管理界面启用/刷新账号时陷入 instance=None 的分裂状态）
    let active_accounts = token_manager.load_accounts().await.unwrap_or(0);

    if active_accounts == 0 {
        tracing::warn!(
            "当前没有可用账号，反代服务已就绪但将按第一道门禁返回无可用账号状态，请通过管理界面启用或添加账号。"
        );
    }

    let mut instance_lock = state.instance.write().await;
    let admin_lock = state.admin_server.read().await;
    let axum_server = admin_lock
        .as_ref()
        .expect("admin server must exist after ensure_admin_server")
        .axum_server
        .clone();

    // 创建服务实例（逻辑启动）。不再保存假的 server_handle：
    // 监听任务的真实句柄已由 AdminServerInstance 持有（见 ensure_admin_server）。
    let instance = ProxyServiceInstance {
        config: config.clone(),
        token_manager: token_manager.clone(),
        axum_server: axum_server.clone(),
    };

    // [FIX] Ensure the server is logically running
    axum_server.set_running(true).await;

    *instance_lock = Some(instance);

    Ok(ProxyStatus {
        running: true,
        port: config.port,
        base_url: format!("http://127.0.0.1:{}", config.port),
        active_accounts,
    })
}

/// 确保管理服务器正在运行
pub async fn ensure_admin_server(
    config: ProxyConfig,
    state: &ProxyServiceState,
    integration: SystemManager,
    cloudflared_state: Arc<crate::runtime::cloudflared::CloudflaredState>,
) -> Result<(), String> {
    let mut admin_lock = state.admin_server.write().await;
    if admin_lock.is_some() {
        return Ok(());
    }

    crate::proxy::config::update_global_audit_config(
        config.experimental.payload_storage_mode.clone(),
        config.experimental.log_retention_days,
        config.experimental.thinking_store_enabled,
        config.experimental.thinking_retention_days,
        Some(config.experimental.thinking_max_memory_turns),
        Some(config.experimental.enable_global_compaction_strip),
    );

    // Ensure monitor exists
    let monitor = ensure_monitor(state, &integration).await;

    // 默认空 TokenManager 用于管理界面
    let app_data_dir = crate::modules::account::get_data_dir()?;
    let token_manager = Arc::new(TokenManager::new(app_data_dir));
    token_manager.set_qos_auto_jail(config.qos_auto_jail);
    // [NEW] 加载账号数据，否则管理界面统计为 0
    let _ = token_manager.load_accounts().await;

    let (axum_server, server_handle) = match crate::proxy::AxumServer::start(
        config.get_bind_address().to_string(),
        config.port,
        token_manager,
        config.custom_mapping.clone(),
        config.request_timeout,
        config.upstream_proxy.clone(),
        config.user_agent_override.clone(),
        crate::proxy::ProxySecurityConfig::from_proxy_config(&config),
        monitor,
        config.experimental.clone(),
        config.debug_logging.clone(),
        integration.clone(),
        cloudflared_state,
        config.proxy_pool.clone(),
        config.only_raw_quota_models,
        config.image_scheduler.clone(),
    )
    .await
    {
        Ok((server, handle)) => (server, handle),
        Err(e) => return Err(format!("启动管理服务器失败: {}", e)),
    };

    *admin_lock = Some(AdminServerInstance {
        axum_server,
        server_handle,
    });

    // [NEW] 初始化全局 Thinking Budget 配置
    crate::proxy::update_thinking_budget_config(config.thinking_budget.clone());
    // [NEW] 初始化全局系统提示词配置
    crate::proxy::update_global_system_prompt_config(config.global_system_prompt.clone());
    crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::update_prompt_rewrite_config(
        &config.prompt_rewrite,
    );
    crate::proxy::pipeline::rotation::set_request_429_grace_ms(
        config.scheduling.resolve_request_429_grace_ms(),
    );
    // [NEW] 初始化全局图像思维模式配置
    crate::proxy::update_image_thinking_mode(config.image_thinking_mode.clone());
    crate::proxy::update_multimodal_config(config.multimodal.clone());
    crate::proxy::update_stream_timeout_config(config.stream_timeouts.clone());
    crate::proxy::update_upload_timeout_config(config.upload_timeouts.clone());
    crate::proxy::config::update_global_audit_config(
        config.experimental.payload_storage_mode.clone(),
        config.experimental.log_retention_days,
        config.experimental.thinking_store_enabled,
        config.experimental.thinking_retention_days,
        Some(config.experimental.thinking_max_memory_turns),
        Some(config.experimental.enable_global_compaction_strip),
    );

    Ok(())
}
