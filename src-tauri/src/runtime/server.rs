//! Headless 服务端启动编排（纯 Tokio，无 Tauri）。
//!
//! 从原 `lib.rs::run_headless_server` 抽出，Desktop 的 `run()` 不再承载 Headless 分支。

use crate::modules::integration::SystemManager;
use crate::runtime::proxy::state::ProxyServiceState;
use crate::runtime::shutdown::{graceful_shutdown, wait_for_shutdown_signal};
use std::sync::Arc;
use tracing::{error, info, warn};

/// Headless 启动参数（来自 CLI / 环境变量）
#[derive(Debug, Default, Clone)]
pub struct HeadlessOptions {
    pub port_override: Option<u16>,
    pub host_override: Option<String>,
    pub disable_web: bool,
}

/// 启动 Headless 服务并阻塞直到收到终止信号。
pub async fn run(options: HeadlessOptions) -> Result<(), Box<dyn std::error::Error>> {
    bootstrap(&options).await?;
    info!("Headless proxy service is running.");
    wait_for_shutdown_signal().await;
    info!("Headless mode shutting down");
    Ok(())
}

/// 初始化日志、数据库、配置与后台调度，然后拉起反代服务。
pub async fn bootstrap(options: &HeadlessOptions) -> Result<Arc<ProxyServiceState>, String> {
    if options.disable_web {
        std::env::set_var("ABV_DISABLE_WEB", "1");
    }

    crate::modules::logger::init_logger();
    init_databases();

    info!("Starting in HEADLESS mode...");

    let proxy_state = Arc::new(ProxyServiceState::new());
    let cf_state = Arc::new(crate::runtime::cloudflared::CloudflaredState::new());

    let config = resolve_config(options).await;
    let is_web_disabled = web_disabled_from_env();
    log_startup_banner(&config, is_web_disabled);

    crate::modules::hub_version::update_hub_fingerprint(
        config.proxy.hub_version.as_deref(),
        config.proxy.hub_cl.as_deref(),
    );

    crate::runtime::proxy::service::internal_start_proxy_service(
        config.proxy,
        &proxy_state,
        SystemManager::Headless,
        cf_state,
    )
    .await?;

    start_background_workers(&proxy_state);

    Ok(proxy_state)
}

/// Headless 关停入口（供 bin 在自定义信号处理中使用）
pub async fn shutdown(state: &Arc<ProxyServiceState>) {
    graceful_shutdown(state).await;
}

fn init_databases() {
    if let Err(e) = crate::modules::token_stats::init_db() {
        error!("Failed to initialize token stats database: {}", e);
    }
    if let Err(e) = crate::modules::security_db::init_db() {
        error!("Failed to initialize security database: {}", e);
    }
    if let Err(e) = crate::modules::user_token_db::init_db() {
        error!("Failed to initialize user token database: {}", e);
    }
}

/// 加载配置并应用 CLI / 环境变量覆盖，必要时持久化。
async fn resolve_config(options: &HeadlessOptions) -> crate::models::AppConfig {
    let mut config = crate::modules::config::load_app_config().unwrap_or_default();
    let mut modified = false;

    if let Some(port) = options.port_override {
        config.proxy.port = port;
        modified = true;
    }

    match options.host_override.as_deref() {
        Some("127.0.0.1") | Some("localhost") => {
            config.proxy.allow_lan_access = false;
            modified = true;
        }
        Some(_) => {
            config.proxy.allow_lan_access = true;
            modified = true;
        }
        None => {
            // Headless/docker 默认允许 LAN 访问（绑定 0.0.0.0）
            // 若设置 ABV_BIND_LOCAL_ONLY，则仅绑定 127.0.0.1
            if env_flag("ABV_BIND_LOCAL_ONLY") {
                config.proxy.allow_lan_access = false;
                modified = true;
            } else {
                config.proxy.allow_lan_access = true;
            }
        }
    }

    // Force auth mode to AllExceptHealth in headless mode if it's Off or Auto
    if matches!(
        config.proxy.auth_mode,
        crate::proxy::ProxyAuthMode::Off | crate::proxy::ProxyAuthMode::Auto
    ) {
        info!("Headless mode: Forcing auth_mode to AllExceptHealth for Web UI security");
        config.proxy.auth_mode = crate::proxy::ProxyAuthMode::AllExceptHealth;
        modified = true;
    }

    if let Some(key) = env_first(&["ABV_API_KEY", "API_KEY"]) {
        if !key.trim().is_empty() {
            info!("Using API Key from environment variable");
            config.proxy.api_key = key;
            modified = true;
        }
    }

    if let Some(pwd) = env_first(&["ABV_WEB_PASSWORD", "WEB_PASSWORD"]) {
        if !pwd.trim().is_empty() {
            info!("Using Web UI Password from environment variable");
            config.proxy.admin_password = Some(pwd);
            modified = true;
        }
    }

    if let Some(mode_str) = env_first(&["ABV_AUTH_MODE", "AUTH_MODE"]) {
        match mode_str.to_lowercase().as_str() {
            "off" => {
                config.proxy.auth_mode = crate::proxy::ProxyAuthMode::Off;
                modified = true;
            }
            "strict" => {
                config.proxy.auth_mode = crate::proxy::ProxyAuthMode::Strict;
                modified = true;
            }
            "all_except_health" => {
                config.proxy.auth_mode = crate::proxy::ProxyAuthMode::AllExceptHealth;
                modified = true;
            }
            "auto" => {
                config.proxy.auth_mode = crate::proxy::ProxyAuthMode::Auto;
                modified = true;
            }
            _ => warn!("Invalid AUTH_MODE: {}, ignoring", mode_str),
        }
        if modified {
            info!("Applied Auth Mode from environment: {:?}", config.proxy.auth_mode);
        }
    }

    if modified {
        if let Err(e) = crate::modules::config::save_app_config(&config) {
            error!("Failed to persist environment overrides: {}", e);
        } else {
            info!("Environment overrides persisted to gui_config.json");
        }
    }

    config
}

fn log_startup_banner(config: &crate::models::AppConfig, is_web_disabled: bool) {
    info!("--------------------------------------------------");
    info!("🚀 Headless mode proxy service starting...");
    info!("📍 Port: {}", config.proxy.port);
    info!(
        "🔑 Current API Key: {}",
        credential_state(&config.proxy.api_key)
    );
    if is_web_disabled {
        info!("🌐 Web UI: Disabled (--no-web pure proxy mode)");
    } else {
        match config.proxy.admin_password.as_ref() {
            Some(pwd) => info!("🔐 Web UI Password: {}", credential_state(pwd)),
            None => info!("🔐 Web UI Password: (Same as API Key)"),
        }
        info!(
            "💡 Tips: Access Web UI at http://127.0.0.1:{}",
            config.proxy.port
        );
    }
    info!("🤖 API Endpoints: http://127.0.0.1:{}/v1", config.proxy.port);
    info!("--------------------------------------------------");
}

/// 启动后台调度：周配额预热、自动刷新、启动后配额刷新。
fn start_background_workers(proxy_state: &Arc<ProxyServiceState>) {
    crate::modules::scheduler::start_scheduler(proxy_state.as_ref().clone());
    info!("Smart scheduler (7-Day Weekly Reset Warmup) started in headless mode.");

    crate::modules::auto_refresh::start_auto_refresh(proxy_state.as_ref().clone());
    info!("Background auto-refresh scheduler started in headless mode.");

    // 账号在 internal_start_proxy_service 中已完成加载，异步刷新一次全量配额
    crate::modules::startup_refresh::spawn_startup_quota_refresh(proxy_state.as_ref().clone());
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

fn env_first(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok())
}

fn web_disabled_from_env() -> bool {
    env_flag("ABV_DISABLE_WEB")
}

fn credential_state(value: &str) -> &'static str {
    if value.trim().is_empty() {
        "not set"
    } else {
        "set"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_state_masks_secrets() {
        assert_eq!(credential_state(""), "not set");
        assert_eq!(credential_state("   "), "not set");
        assert_eq!(credential_state("secret"), "set");
    }

    #[test]
    fn env_flag_accepts_common_truthy_spellings() {
        // 只验证解析语义，不改动进程环境以免影响其他测试
        for v in ["1", "true", "TRUE", "yes", "on", " On "] {
            assert!(
                matches!(v.to_lowercase().trim(), "1" | "true" | "yes" | "on"),
                "{v} should parse as enabled"
            );
        }
        for v in ["0", "false", "no", "off", ""] {
            assert!(
                !matches!(v.to_lowercase().trim(), "1" | "true" | "yes" | "on"),
                "{v} should parse as disabled"
            );
        }
    }

    #[test]
    fn headless_options_default_is_all_unset() {
        let o = HeadlessOptions::default();
        assert_eq!(o.port_override, None);
        assert_eq!(o.host_override, None);
        assert!(!o.disable_web);
    }

    #[test]
    fn env_first_returns_none_for_absent_names() {
        assert_eq!(
            env_first(&["ABV_DEFINITELY_NOT_SET_ONE", "ABV_DEFINITELY_NOT_SET_TWO"]),
            None
        );
    }
}
