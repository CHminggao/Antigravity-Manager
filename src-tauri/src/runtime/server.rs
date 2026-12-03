//! Headless 服务端启动编排（纯 Tokio，无 Tauri）。
//!
//! 原为 `lib.rs::run_headless_server`；Desktop 的 `run()` 不再承载 Headless 分支。
//! 配置覆盖与关停语义跟随 upstream（ABV_PORT / ABV_HOST / hub 指纹覆盖 /
//! SIGTERM 优雅关停），保证与上游容器行为一致。

use crate::modules::integration::SystemManager;
use crate::runtime::proxy::state::ProxyServiceState;
use crate::runtime::shutdown;
use std::sync::Arc;
use tracing::{error, info, warn};

/// Headless 启动参数（来自 CLI）
#[derive(Debug, Default, Clone)]
pub struct HeadlessOptions {
    pub port_override: Option<u16>,
    pub host_override: Option<String>,
    pub disable_web: bool,
}

/// 启动 Headless 服务并阻塞直到收到终止信号。
pub async fn run(options: HeadlessOptions) -> Result<(), Box<dyn std::error::Error>> {
    let state = bootstrap(&options).await?;
    info!("Headless proxy service is running.");

    let signal_name = shutdown::wait_for_shutdown_signal().await;
    info!(
        "Headless mode received {}, shutting down proxy service cleanly...",
        signal_name
    );
    shutdown::graceful_shutdown(&state).await;
    info!("Headless mode shutdown complete");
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

    let config = resolve_config(options);
    let is_web_disabled = web_disabled_from_env();
    log_startup_banner(&config, is_web_disabled);

    crate::modules::hub_version::update_hub_fingerprint(
        config.proxy.hub_version.as_deref(),
        config.proxy.hub_cl.as_deref(),
        config.proxy.hub_platform.as_deref(),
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

/// Headless 关停入口
pub async fn shutdown(state: &Arc<ProxyServiceState>) {
    shutdown::graceful_shutdown(state).await;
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

/// 加载配置并应用 CLI / 环境变量覆盖。
///
/// 语义与上游保持一致：`--port` / `ABV_PORT` / `PORT` 与 `--host` / `ABV_HOST`
/// 视为**仅当次生效**，不写回磁盘；安全与 Hub 类覆盖会持久化，但会先恢复
/// 端口/绑定地址的磁盘值，避免 WebUI 与磁盘配置漂移。
fn resolve_config(options: &HeadlessOptions) -> crate::models::AppConfig {
    let mut config = crate::modules::config::load_app_config().unwrap_or_default();
    let disk_port = config.proxy.port;
    let disk_allow_lan = config.proxy.allow_lan_access;
    let mut persist_modified = false;

    let effective_port = options.port_override.or_else(|| {
        std::env::var("ABV_PORT")
            .or_else(|_| std::env::var("PORT"))
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
    });
    if let Some(port) = effective_port {
        config.proxy.port = port;
    }

    let effective_host = options
        .host_override
        .clone()
        .or_else(|| std::env::var("ABV_HOST").ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());

    let has_ephemeral_host = effective_host.is_some();
    if let Some(host) = effective_host {
        let is_loopback = crate::proxy::ProxyConfig::is_loopback_host(&host);
        config.proxy.allow_lan_access = !is_loopback;
        config.proxy.bind_host = Some(host);
    } else {
        // Headless/docker 默认允许 LAN（绑定 0.0.0.0）
        // 若设置 ABV_BIND_LOCAL_ONLY 则仅绑定 127.0.0.1
        config.proxy.bind_host = None;
        let desired_lan = !env_flag("ABV_BIND_LOCAL_ONLY");
        if config.proxy.allow_lan_access != desired_lan {
            config.proxy.allow_lan_access = desired_lan;
            persist_modified = true;
        }
    }

    // Headless 强制 auth_mode 为 AllExceptHealth（避免 Web UI 裸奔）
    if matches!(
        config.proxy.auth_mode,
        crate::proxy::ProxyAuthMode::Off | crate::proxy::ProxyAuthMode::Auto
    ) {
        info!("Headless mode: Forcing auth_mode to AllExceptHealth for Web UI security");
        config.proxy.auth_mode = crate::proxy::ProxyAuthMode::AllExceptHealth;
        persist_modified = true;
    }

    if let Some(key) = env_first(&["ABV_API_KEY", "API_KEY"]) {
        if !key.trim().is_empty() && config.proxy.api_key != key {
            info!("Using API Key from environment variable");
            config.proxy.api_key = key;
            persist_modified = true;
        }
    }

    if let Some(pwd) = env_first(&["ABV_WEB_PASSWORD", "WEB_PASSWORD"]) {
        if !pwd.trim().is_empty() && config.proxy.admin_password.as_deref() != Some(pwd.as_str()) {
            info!("Using Web UI Password from environment variable");
            config.proxy.admin_password = Some(pwd);
            persist_modified = true;
        }
    }

    if let Some(mode_str) = env_first(&["ABV_AUTH_MODE", "AUTH_MODE"]) {
        let mode = match mode_str.to_lowercase().as_str() {
            "off" => Some(crate::proxy::ProxyAuthMode::Off),
            "strict" => Some(crate::proxy::ProxyAuthMode::Strict),
            "all_except_health" => Some(crate::proxy::ProxyAuthMode::AllExceptHealth),
            "auto" => Some(crate::proxy::ProxyAuthMode::Auto),
            _ => {
                warn!("Invalid AUTH_MODE: {}, ignoring", mode_str);
                None
            }
        };
        if let Some(m) = mode {
            if std::mem::discriminant(&config.proxy.auth_mode) != std::mem::discriminant(&m) {
                info!("Using Auth Mode from environment variable: {:?}", m);
                config.proxy.auth_mode = m;
                persist_modified = true;
            }
        }
    }

    let env_hub_version = env_first(&["ABV_HUB_VERSION", "HUB_VERSION"]);
    let env_hub_cl = env_first(&["ABV_HUB_CL", "HUB_CL"]);
    let env_hub_platform = env_first(&["ABV_HUB_PLATFORM", "HUB_PLATFORM"]);
    if crate::modules::hub_version::apply_hub_env_overrides(
        &mut config.proxy,
        env_hub_version.as_deref(),
        env_hub_cl.as_deref(),
        env_hub_platform.as_deref(),
    ) {
        info!("Using Hub fingerprint configuration from environment variables");
        persist_modified = true;
    }

    if persist_modified {
        let mut disk_config = config.clone();
        // 当次生效的端口/绑定地址不落盘
        if effective_port.is_some() {
            disk_config.proxy.port = disk_port;
        }
        if has_ephemeral_host {
            disk_config.proxy.allow_lan_access = disk_allow_lan;
        }
        if let Err(e) = crate::modules::config::save_app_config(&disk_config) {
            warn!("Failed to save headless config overrides: {}", e);
        }
    }

    config
}

fn log_startup_banner(config: &crate::models::AppConfig, is_web_disabled: bool) {
    // 监听 0.0.0.0/:: 时对用户展示回环地址，避免误导为可直接访问
    let display_host = match config.proxy.get_bind_address() {
        "0.0.0.0" | "::" | "[::]" => "127.0.0.1".to_string(),
        h if h.contains(':') && !h.starts_with('[') => format!("[{}]", h),
        h => h.to_string(),
    };

    info!("--------------------------------------------------");
    info!("🚀 Headless mode proxy service starting...");
    info!(
        "📍 Listen: {}:{}",
        config.proxy.get_bind_address(),
        config.proxy.port
    );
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
            "💡 Tips: Access Web UI at http://{}:{}",
            display_host, config.proxy.port
        );
    }
    info!(
        "🤖 API Endpoints: http://{}:{}/v1",
        display_host, config.proxy.port
    );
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
