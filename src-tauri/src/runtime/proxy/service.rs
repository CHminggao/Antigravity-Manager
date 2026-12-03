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
async fn ensure_monitor(state: &ProxyServiceState) -> Arc<ProxyMonitor> {
    let mut monitor_lock = state.monitor.write().await;
    if monitor_lock.is_none() {
        let monitor = Arc::new(ProxyMonitor::new(1000));
        crate::proxy::monitor::register_global_monitor(&monitor);
        *monitor_lock = Some(monitor);
    }
    monitor_lock.as_ref().unwrap().clone()
}

#[allow(clippy::too_many_arguments)]
async fn start_admin_axum_server(
    host: String,
    port: u16,
    token_manager: Arc<TokenManager>,
    config: &ProxyConfig,
    monitor: Arc<ProxyMonitor>,
    integration: SystemManager,
    cloudflared_state: Arc<crate::runtime::cloudflared::CloudflaredState>,
    proxy_pool: crate::proxy::config::ProxyPoolConfig,
) -> Result<(crate::proxy::AxumServer, tokio::task::JoinHandle<()>), String> {
    crate::proxy::AxumServer::start(
        host,
        port,
        token_manager,
        config.custom_mapping.clone(),
        config.request_timeout,
        config.upstream_proxy.clone(),
        config.user_agent_override.clone(),
        crate::proxy::ProxySecurityConfig::from_proxy_config(config),
        monitor,
        config.experimental.clone(),
        config.debug_logging.clone(),
        integration,
        cloudflared_state,
        proxy_pool,
        config.only_raw_quota_models,
        config.image_scheduler.clone(),
        config.text_scheduler,
    )
    .await
    .map_err(|e| format!("启动管理服务器失败: {}", e))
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
    {
        let monitor = ensure_monitor(state).await;
        monitor.set_enabled(config.enable_logging);
        monitor.set_capture_health_logs(config.capture_health_logs);
    }

    // 檢查並啟動管理服務器（如果尚未運行 / 监听地址变化则重绑）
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
            .expect("admin server must exist after ensure_admin_server")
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
    token_manager.set_silent_mode(crate::modules::config::is_silent_mode_effective(
        &app_config,
    ));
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

    // 🆕 [FIX #4004] 恢复模型账号绑定设置
    token_manager
        .update_model_bindings(config.model_bindings.clone())
        .await;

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

    // 创建服务实例（逻辑启动）。监听任务句柄由 AdminServerInstance 持有。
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

/// 确保管理服务器正在运行；监听端口/地址变化时按上游策略重绑。
pub async fn ensure_admin_server(
    config: ProxyConfig,
    state: &ProxyServiceState,
    integration: SystemManager,
    cloudflared_state: Arc<crate::runtime::cloudflared::CloudflaredState>,
) -> Result<(), String> {
    let mut admin_lock = state.admin_server.write().await;
    let desired_host = config.get_bind_address().to_string();

    enum RebindMode {
        Fresh,
        DifferentPort {
            tm: Arc<TokenManager>,
            prev_pool_cfg: crate::proxy::config::ProxyPoolConfig,
        },
        SamePortDifferentHost {
            old_host: String,
            old_port: u16,
            prev_pool_cfg: crate::proxy::config::ProxyPoolConfig,
        },
    }

    let rebind_mode = if let Some(existing) = admin_lock.as_ref() {
        if existing.axum_server.port == config.port && existing.axum_server.host == desired_host {
            return Ok(());
        }
        tracing::info!(
            "Admin server listener config changed ({}:{} -> {}:{}), rebinding...",
            existing.axum_server.host,
            existing.axum_server.port,
            desired_host,
            config.port
        );
        let prev_pool_cfg = existing.axum_server.proxy_pool_state.read().await.clone();
        if existing.axum_server.port != config.port {
            RebindMode::DifferentPort {
                tm: existing.axum_server.token_manager.clone(),
                prev_pool_cfg,
            }
        } else {
            RebindMode::SamePortDifferentHost {
                old_host: existing.axum_server.host.clone(),
                old_port: existing.axum_server.port,
                prev_pool_cfg,
            }
        }
    } else {
        RebindMode::Fresh
    };

    crate::proxy::config::update_global_audit_config(
        config.experimental.payload_storage_mode.clone(),
        config.experimental.log_retention_days,
        config.experimental.thinking_store_enabled,
        config.experimental.thinking_retention_days,
        Some(config.experimental.thinking_max_memory_turns),
        Some(config.experimental.enable_global_compaction_strip),
    );
    crate::proxy::config::set_request_type_mode(&config.experimental.request_type_mode);

    let monitor = ensure_monitor(state).await;

    let (axum_server, server_handle) = match rebind_mode {
        RebindMode::Fresh => {
            let app_data_dir = crate::modules::account::get_data_dir()?;
            let tm = Arc::new(TokenManager::new(app_data_dir));
            tm.set_qos_auto_jail(config.qos_auto_jail);
            tm.set_silent_mode(crate::modules::config::is_silent_mode_enabled());
            let _ = tm.load_accounts().await;
            if let Some(ref account_id) = config.preferred_account_id {
                let trimmed = account_id.trim();
                if !trimmed.is_empty() {
                    tm.set_preferred_account(Some(trimmed.to_string())).await;
                }
            }
            start_admin_axum_server(
                desired_host,
                config.port,
                tm,
                &config,
                monitor,
                integration,
                cloudflared_state,
                config.proxy_pool.clone(),
            )
            .await?
        }
        RebindMode::DifferentPort { tm, prev_pool_cfg } => {
            tm.set_qos_auto_jail(config.qos_auto_jail);
            if let Some(ref account_id) = config.preferred_account_id {
                let trimmed = account_id.trim();
                if !trimmed.is_empty() {
                    tm.set_preferred_account(Some(trimmed.to_string())).await;
                }
            }
            // 先在新端口启动；失败时旧实例仍留在 admin_lock 中
            match start_admin_axum_server(
                desired_host,
                config.port,
                tm,
                &config,
                monitor,
                integration,
                cloudflared_state,
                config.proxy_pool.clone(),
            )
            .await
            {
                Ok(started) => {
                    if let Some(old) = admin_lock.take() {
                        old.stop_listener_only().await;
                    }
                    started
                }
                Err(e) => {
                    let pool =
                        crate::proxy::proxy_pool::init_or_update_global_proxy_pool(prev_pool_cfg)
                            .await;
                    pool.start_health_check_loop();
                    return Err(e);
                }
            }
        }
        RebindMode::SamePortDifferentHost {
            old_host,
            old_port,
            prev_pool_cfg,
        } => {
            let old = admin_lock.take().expect("admin_lock checked Some");
            let tm = old.axum_server.token_manager.clone();
            tm.set_qos_auto_jail(config.qos_auto_jail);
            if let Some(ref account_id) = config.preferred_account_id {
                let trimmed = account_id.trim();
                if !trimmed.is_empty() {
                    tm.set_preferred_account(Some(trimmed.to_string())).await;
                }
            }
            old.stop().await;

            match start_admin_axum_server(
                desired_host,
                config.port,
                tm.clone(),
                &config,
                monitor.clone(),
                integration.clone(),
                cloudflared_state.clone(),
                config.proxy_pool.clone(),
            )
            .await
            {
                Ok(started) => started,
                Err(e) => {
                    // 回滚到原监听地址，保证 WebUI 与健康检查循环存活
                    if let Ok((rb_server, rb_handle)) = start_admin_axum_server(
                        old_host,
                        old_port,
                        tm,
                        &config,
                        monitor,
                        integration,
                        cloudflared_state,
                        prev_pool_cfg,
                    )
                    .await
                    {
                        *admin_lock = Some(AdminServerInstance {
                            axum_server: rb_server,
                            server_handle: rb_handle,
                        });
                    }
                    return Err(e);
                }
            }
        }
    };

    *admin_lock = Some(AdminServerInstance {
        axum_server,
        server_handle,
    });

    // 全局运行期配置同步
    crate::proxy::update_thinking_budget_config(config.thinking_budget.clone());
    crate::proxy::update_global_system_prompt_config(config.global_system_prompt.clone());
    crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::update_prompt_rewrite_config(
        &config.prompt_rewrite,
    );
    crate::proxy::pipeline::rotation::set_request_429_grace_ms(
        config.scheduling.resolve_request_429_grace_ms(),
    );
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
    crate::proxy::config::set_request_type_mode(&config.experimental.request_type_mode);

    Ok(())
}
