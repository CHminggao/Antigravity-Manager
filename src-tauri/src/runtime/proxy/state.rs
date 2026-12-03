//! 反代服务运行时状态与生命周期管理。
//!
//! 与 Tauri 完全解耦：Desktop 通过 `tauri::State` 共享同一份 [`ProxyServiceState`]，
//! Headless 直接在 `runtime::server` 中持有它。

use crate::proxy::monitor::{ProxyMonitor, ProxyRequestLog, ProxyStats};
use crate::proxy::{ProxyConfig, ProxyPoolConfig, TokenManager};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 反代服务状态
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyStatus {
    pub running: bool,
    pub port: u16,
    pub base_url: String,
    pub active_accounts: usize,
}

/// 反代服务全局状态
#[derive(Clone)]
pub struct ProxyServiceState {
    pub instance: Arc<RwLock<Option<ProxyServiceInstance>>>,
    pub monitor: Arc<RwLock<Option<Arc<ProxyMonitor>>>>,
    pub admin_server: Arc<RwLock<Option<AdminServerInstance>>>, // [NEW] 常驻管理服务器
    pub starting: Arc<AtomicBool>, // [NEW] 标识是否正在启动中，防止死锁
}

pub struct AdminServerInstance {
    pub axum_server: crate::proxy::AxumServer,
    pub server_handle: tokio::task::JoinHandle<()>,
}

impl AdminServerInstance {
    async fn finish_stop(self) {
        let mut handle = self.server_handle;
        let _ = tokio::time::timeout(std::time::Duration::from_millis(1000), &mut handle).await;
        if !handle.is_finished() {
            handle.abort();
        }
    }

    /// 优雅停止管理服务器并等待监听任务退出释放端口
    pub async fn stop(self) {
        self.axum_server.stop();
        self.finish_stop().await;
    }

    /// 仅停止监听任务并等待端口释放，保留共享的全局代理池健康检查循环
    pub async fn stop_listener_only(self) {
        self.axum_server.stop_listener_only();
        self.finish_stop().await;
    }
}

/// 反代服务实例
pub struct ProxyServiceInstance {
    pub config: ProxyConfig,
    pub token_manager: Arc<TokenManager>,
    pub axum_server: crate::proxy::AxumServer,
}

impl ProxyServiceState {
    pub fn new() -> Self {
        Self {
            instance: Arc::new(RwLock::new(None)),
            monitor: Arc::new(RwLock::new(None)),
            admin_server: Arc::new(RwLock::new(None)),
            starting: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 获取当前所有活跃 AxumServer（按 TokenManager 指针去重，统一覆盖 instance 与 admin_server）
    pub async fn active_axum_servers(&self) -> Vec<crate::proxy::AxumServer> {
        let mut servers: Vec<crate::proxy::AxumServer> = Vec::new();
        {
            let instance_lock = self.instance.read().await;
            if let Some(instance) = instance_lock.as_ref() {
                servers.push(instance.axum_server.clone());
            }
        }
        {
            let admin_lock = self.admin_server.read().await;
            if let Some(admin) = admin_lock.as_ref() {
                let seen = servers
                    .iter()
                    .any(|s| Arc::ptr_eq(&s.token_manager, &admin.axum_server.token_manager));
                if !seen {
                    servers.push(admin.axum_server.clone());
                }
            }
        }
        servers
    }

    /// 获取主用 AxumServer（优先 instance，其次 admin_server）
    pub async fn primary_axum_server(&self) -> Option<crate::proxy::AxumServer> {
        {
            let instance_lock = self.instance.read().await;
            if let Some(instance) = instance_lock.as_ref() {
                return Some(instance.axum_server.clone());
            }
        }
        {
            let admin_lock = self.admin_server.read().await;
            if let Some(admin) = admin_lock.as_ref() {
                return Some(admin.axum_server.clone());
            }
        }
        None
    }

    /// 获取当前所有去重后的 TokenManager 实例
    pub async fn active_token_managers(&self) -> Vec<Arc<TokenManager>> {
        self.active_axum_servers()
            .await
            .into_iter()
            .map(|s| s.token_manager)
            .collect()
    }

    /// 当前运行状态（供 API / 前端展示）
    pub async fn status(&self) -> ProxyStatus {
        // 优先检查启动标志，避免被写锁阻塞
        if self.starting.load(Ordering::SeqCst) {
            return ProxyStatus {
                running: false,
                port: 0,
                base_url: "starting".to_string(),
                active_accounts: 0,
            };
        }
        match self.instance.read().await.as_ref() {
            Some(instance) => ProxyStatus {
                running: true,
                port: instance.config.port,
                base_url: format!("http://127.0.0.1:{}", instance.config.port),
                active_accounts: instance.token_manager.len(),
            },
            None => match self.admin_server.read().await.as_ref() {
                Some(admin) => ProxyStatus {
                    running: false,
                    port: admin.axum_server.port,
                    base_url: format!("http://127.0.0.1:{}", admin.axum_server.port),
                    active_accounts: admin.axum_server.token_manager.len(),
                },
                None => ProxyStatus {
                    running: false,
                    port: 0,
                    base_url: String::new(),
                    active_accounts: 0,
                },
            },
        }
    }

    /// 逻辑停止反代服务（保留常驻管理服务器）
    pub async fn stop_proxy(&self) {
        let mut instance_lock = self.instance.write().await;
        if let Some(instance) = instance_lock.take() {
            instance.axum_server.set_running(false).await;
            tracing::info!("Proxy service stopped (admin server kept alive)");
        }
    }

    /// 停止管理服务器并清空全部实例（进程退出前调用）。
    ///
    /// 对齐 upstream `shutdown_headless_service`：**不修改任何持久化配置**
    /// （保留 auto_start 等），仅中止后台任务、释放监听端口。
    pub async fn shutdown(&self) {
        shutdown_headless(self).await;
        self.monitor.write().await.take();
    }

    /// 监控器统计（供前端/API 使用）
    pub async fn stats(&self) -> ProxyStats {
        let monitor_lock = self.monitor.read().await;
        match monitor_lock.as_ref() {
            Some(monitor) => monitor.get_stats().await,
            None => ProxyStats::default(),
        }
    }

    /// 最近日志（供前端/API 使用）
    pub async fn recent_logs(&self, limit: usize) -> Vec<ProxyRequestLog> {
        let monitor_lock = self.monitor.read().await;
        match monitor_lock.as_ref() {
            Some(monitor) => monitor.get_logs(limit).await,
            None => Vec::new(),
        }
    }
}

impl Default for ProxyServiceState {
    fn default() -> Self {
        Self::new()
    }
}

/// 关停反代与管理服务，且不修改任何持久化配置（用于收到终止信号时）。
pub async fn shutdown_headless(state: &ProxyServiceState) {
    let instance = state.instance.write().await.take();
    if let Some(instance) = instance {
        instance.token_manager.abort_background_tasks().await;
        instance.axum_server.set_running(false).await;
    }

    let admin = state.admin_server.write().await.take();
    if let Some(admin) = admin {
        admin.axum_server.token_manager.abort_background_tasks().await;
        admin.axum_server.set_running(false).await;
        admin.stop().await;
    }
}

/// 反代池配置（保持原 `commands::proxy` 的公开 API 形状）
pub async fn proxy_pool_config(state: &ProxyServiceState) -> Result<ProxyPoolConfig, String> {
    match state.primary_axum_server().await {
        Some(server) => Ok(server.proxy_pool_state.read().await.clone()),
        None => Err("服务未运行".to_string()),
    }
}

/// 生成 API Key
pub fn generate_api_key() -> String {
    format!("sk-{}", uuid::Uuid::new_v4().simple())
}

/// 重新加载账号（主应用添加/删除账号后调用），返回最新启用账号数
pub async fn reload_proxy_accounts(state: &ProxyServiceState) -> Result<usize, String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }

    let mut latest_count = 0usize;
    for tm in managers {
        // [FIX #820] 先清除陈旧会话绑定，避免切号后请求仍被路由到旧账号
        tm.clear_all_sessions();
        latest_count = tm
            .load_accounts()
            .await
            .map_err(|e| format!("重新加载账号失败: {}", e))?;
    }
    Ok(latest_count)
}

/// 当前调度配置
pub async fn get_scheduling_config(
    state: &ProxyServiceState,
) -> Result<crate::proxy::StickySessionConfig, String> {
    match state.active_token_managers().await.first() {
        Some(tm) => Ok(tm.get_sticky_config().await),
        None => Ok(crate::proxy::StickySessionConfig::default()),
    }
}

/// 更新调度配置（运行中实例 + 持久化）
pub async fn update_scheduling_config(
    state: &ProxyServiceState,
    config: crate::proxy::StickySessionConfig,
) -> Result<(), String> {
    for tm in state.active_token_managers().await {
        tm.update_sticky_config(config.clone()).await;
    }
    let mut app_config = crate::modules::config::load_app_config()?;
    app_config.proxy.scheduling = config;
    crate::modules::config::save_app_config(&app_config)
}

/// 清除所有会话绑定
pub async fn clear_session_bindings(state: &ProxyServiceState) -> Result<(), String> {
    for tm in state.active_token_managers().await {
        tm.clear_all_sessions();
    }
    Ok(())
}

/// 设置固定账号（None 表示取消固定）
pub async fn set_preferred_account(
    state: &ProxyServiceState,
    account_id: Option<String>,
) -> Result<(), String> {
    for tm in state.active_token_managers().await {
        tm.set_preferred_account(account_id.clone()).await;
    }
    Ok(())
}

/// 读取当前固定账号
pub async fn get_preferred_account(state: &ProxyServiceState) -> Result<Option<String>, String> {
    match state.active_token_managers().await.first() {
        Some(tm) => Ok(tm.get_preferred_account().await),
        None => Ok(None),
    }
}

/// 清除单账号限流记忆
pub async fn clear_rate_limit(state: &ProxyServiceState, account_id: &str) -> Result<(), String> {
    for tm in state.active_token_managers().await {
        tm.clear_rate_limit_memory(account_id);
    }
    Ok(())
}

/// 清除全部限流记忆
pub async fn clear_all_rate_limits(state: &ProxyServiceState) -> Result<(), String> {
    for tm in state.active_token_managers().await {
        tm.clear_all_rate_limits();
    }
    Ok(())
}

/// 触发代理池健康检查并返回更新后的配置
pub async fn check_proxy_health(state: &ProxyServiceState) -> Result<ProxyPoolConfig, String> {
    let Some(server) = state.primary_axum_server().await else {
        return Err("服务未运行".to_string());
    };
    let pool_state = server.proxy_pool_state.clone();
    let manager = crate::proxy::proxy_pool::ProxyPoolManager::new(pool_state.clone());
    manager.health_check().await?;
    let config = pool_state.read().await.clone();
    Ok(config)
}

/// 模型连通性 / 预热探测
pub async fn test_model_connectivity(
    state: &ProxyServiceState,
    model: &str,
    target_account_id: Option<String>,
) -> Result<crate::proxy::handlers::warmup::WarmupResponse, String> {
    let port = match state.primary_axum_server().await {
        Some(server) if *server.is_running.read().await => server.port,
        _ => return Err("反代服务未运行，请先在代理页面启动反代服务".to_string()),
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
        let probe = crate::modules::probe::pick_auto_probe_account(&accounts, model, false)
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

    resp.json::<crate::proxy::handlers::warmup::WarmupResponse>()
        .await
        .map_err(|e| format!("解析预热检测结果失败: {}", e))
}

/// 逻辑停止反代服务（保留常驻管理服务器，持久化 auto_start=false）
pub async fn stop_proxy_service(state: &ProxyServiceState) -> Result<(), String> {
    let mut instance_lock = state.instance.write().await;

    // 停止 Axum 服务器 (仅逻辑停止，不杀死进程)
    if let Some(instance) = instance_lock.take() {
        instance.token_manager.abort_background_tasks().await;
        instance.axum_server.set_running(false).await;
        // 不调用 axum_server.stop()，防止杀死 Admin Server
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

    // 对齐 Web/Docker admin_stop_proxy_service (#1166)：持久化 auto_start = false
    if let Ok(mut app_config) = crate::modules::config::load_app_config() {
        app_config.proxy.auto_start = false;
        if let Err(e) = crate::modules::config::save_app_config(&app_config) {
            tracing::warn!("Failed to persist auto_start=false: {}", e);
        } else {
            tracing::info!("Persisted auto_start=false to gui_config.json");
        }
    }

    Ok(())
}

/// 非阻塞状态快照（前端高频轮询用，避免锁排队）
pub fn snapshot_proxy_status(state: &ProxyServiceState) -> ProxyStatus {
    // 优先检查启动标志，避免被写锁阻塞
    if state.starting.load(Ordering::SeqCst) {
        return ProxyStatus {
            running: false,
            port: 0,
            base_url: "starting".to_string(),
            active_accounts: 0,
        };
    }

    let Ok(instance_lock) = state.instance.try_read() else {
        return ProxyStatus {
            running: false,
            port: 0,
            base_url: "busy".to_string(),
            active_accounts: 0,
        };
    };

    if let Some(instance) = instance_lock.as_ref() {
        return ProxyStatus {
            running: true,
            port: instance.config.port,
            base_url: format!("http://127.0.0.1:{}", instance.config.port),
            active_accounts: instance.token_manager.len(),
        };
    }

    if let Ok(admin_lock) = state.admin_server.try_read() {
        if let Some(admin) = admin_lock.as_ref() {
            let running = admin
                .axum_server
                .is_running
                .try_read()
                .map(|g| *g)
                .unwrap_or(false);
            if running {
                return ProxyStatus {
                    running: true,
                    port: admin.axum_server.port,
                    base_url: format!("http://127.0.0.1:{}", admin.axum_server.port),
                    active_accounts: admin.axum_server.token_manager.len(),
                };
            }
        }
    }

    ProxyStatus {
        running: false,
        port: 0,
        base_url: String::new(),
        active_accounts: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_service_state_helpers_cover_admin_only_and_deduplicate() {
        let state = ProxyServiceState::new();
        assert!(state.active_axum_servers().await.is_empty());
        assert!(state.primary_axum_server().await.is_none());
        assert!(!state.status().await.running);
        assert_eq!(state.stats().await.total_requests, 0);
        assert!(state.recent_logs(10).await.is_empty());
        assert!(proxy_pool_config(&state).await.is_err());
    }

    #[tokio::test]
    async fn snapshot_reports_not_running_for_fresh_state() {
        let state = ProxyServiceState::new();
        let snap = snapshot_proxy_status(&state);
        assert!(!snap.running);
        assert_eq!(snap.port, 0);
        assert_eq!(snap.active_accounts, 0);
        assert!(snap.base_url.is_empty());
    }

    #[tokio::test]
    async fn snapshot_reports_starting_while_starting_flag_is_set() {
        let state = ProxyServiceState::new();
        state.starting.store(true, Ordering::SeqCst);
        let snap = snapshot_proxy_status(&state);
        assert!(!snap.running);
        assert_eq!(snap.base_url, "starting");
    }

    #[tokio::test]
    async fn stop_proxy_on_idle_state_returns_error() {
        // 无运行实例时应返回「服务未运行」而非静默成功，与前端按钮语义一致
        let state = ProxyServiceState::new();
        assert_eq!(stop_proxy_service(&state).await.unwrap_err(), "服务未运行");
    }

    #[tokio::test]
    async fn reload_without_running_service_is_an_error() {
        let state = ProxyServiceState::new();
        assert_eq!(
            reload_proxy_accounts(&state).await.unwrap_err(),
            "服务未运行"
        );
    }

    #[tokio::test]
    async fn preferred_account_and_scheduling_are_noops_when_idle() {
        // 服务未运行时不 panic，返回中性值
        let state = ProxyServiceState::new();
        assert_eq!(get_preferred_account(&state).await.unwrap(), None);
        assert!(set_preferred_account(&state, Some("acc_1".into()))
            .await
            .is_ok());
        assert!(clear_session_bindings(&state).await.is_ok());
        assert!(clear_all_rate_limits(&state).await.is_ok());
        assert!(get_scheduling_config(&state).await.is_ok());
    }

    #[test]
    fn generated_api_key_has_expected_shape() {
        let key = generate_api_key();
        assert!(key.starts_with("sk-"));
        // 32 位 hex UUID（simple 格式）
        assert_eq!(key.len(), 3 + 32);
        assert!(key[3..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(key, generate_api_key());
    }
}
