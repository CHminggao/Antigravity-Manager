//! 账号运维操作（Desktop / Headless 共用）。
//!
//! 原实现散落在 `commands/mod.rs` 的 `#[tauri::command]` 中，现抽出为纯业务函数，
//! 由 `commands` 层的 Tauri 适配器与 `proxy::server` 的管理 API 共同调用。

use crate::modules;

/// 规范化并校验标签串（逗号分隔，去重，单标签 <=15 字，最多 8 个）。
pub(crate) fn normalize_and_validate_account_label(
    raw_label: &str,
) -> Result<Option<String>, String> {
    let mut tags: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for segment in raw_label.split([',', '，']) {
        let trimmed = segment.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > 15 {
            return Err("单个标签长度不能超过15个字符".to_string());
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            tags.push(trimmed.to_string());
        }
    }

    if tags.is_empty() {
        return Ok(None);
    }
    if tags.len() > 8 {
        return Err("最多只能添加 8 个标签".to_string());
    }
    Ok(Some(tags.join(",")))
}

/// 更新账号自定义标签（前端展示名）。
pub fn update_account_label(account_id: &str, label: &str) -> Result<(), String> {
    let normalized = normalize_and_validate_account_label(label)?;

    modules::logger::log_info(&format!(
        "更新账号标签: {} -> {:?}",
        account_id,
        normalized.as_deref().unwrap_or("无")
    ));

    // 1. 读取账号文件
    let data_dir = modules::account::get_data_dir()?;
    let account_path = data_dir
        .join("accounts")
        .join(format!("{}.json", account_id));

    if !account_path.exists() {
        return Err(format!("账号文件不存在: {}", account_id));
    }

    let content =
        std::fs::read_to_string(&account_path).map_err(|e| format!("读取账号文件失败: {}", e))?;

    let mut account_json: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("解析账号文件失败: {}", e))?;

    // 2. 更新 custom_label 字段
    match &normalized {
        None => {
            account_json["custom_label"] = serde_json::Value::Null;
        }
        Some(val) => {
            account_json["custom_label"] = serde_json::Value::String(val.clone());
        }
    }

    // 3. 保存到磁盘
    let json_str = serde_json::to_string_pretty(&account_json)
        .map_err(|e| format!("序列化账号数据失败: {}", e))?;
    std::fs::write(&account_path, json_str).map_err(|e| format!("写入账号文件失败: {}", e))?;

    modules::logger::log_info(&format!(
        "账号标签已更新: {} ({})",
        account_id,
        normalized.unwrap_or_else(|| "已清除".to_string())
    ));

    Ok(())
}

/// 获取 Antigravity 可执行文件路径
pub fn get_antigravity_path(bypass_config: Option<bool>) -> Result<String, String> {
    // 1. 优先从配置查询 (除非明确要求绕过)
    if bypass_config != Some(true) {
        if let Ok(config) = modules::config::load_app_config() {
            if let Some(path) = config.antigravity_executable {
                if std::path::Path::new(&path).exists() {
                    return Ok(path);
                }
            }
        }
    }

    // 2. 执行实时探测
    match modules::process::get_antigravity_executable_path(None) {
        Some(path) => Ok(path.to_string_lossy().to_string()),
        None => Err("未找到 Antigravity 安装路径".to_string()),
    }
}

/// 获取正在运行的 Antigravity 进程启动参数
pub fn get_antigravity_args() -> Result<Vec<String>, String> {
    match modules::process::get_args_from_running_process(None) {
        Some(args) => Ok(args),
        None => Err("未找到正在运行的 Antigravity 进程".to_string()),
    }
}

/// 清理 Antigravity 缓存
pub fn clear_antigravity_cache() -> Result<modules::cache::ClearResult, String> {
    modules::cache::clear_antigravity_cache(None)
}

/// 列出已存在的 Antigravity 缓存路径
pub fn get_antigravity_cache_paths() -> Result<Vec<String>, String> {
    Ok(modules::cache::get_existing_cache_paths()
        .into_iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect())
}

/// 清理日志缓存
pub fn clear_log_cache() -> Result<(), String> {
    modules::logger::clear_logs()
}

/// 打开数据目录（无桌面环境下仅记录路径，不启动外部程序）
pub fn open_data_folder() -> Result<(), String> {
    let path = modules::account::get_data_dir()?;

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("打开文件夹失败: {}", e))?;
    }

    #[cfg(target_os = "windows")]
    {
        use crate::utils::command::CommandExtWrapper;
        std::process::Command::new("explorer")
            .creation_flags_windows()
            .arg(&path)
            .spawn()
            .map_err(|e| format!("打开文件夹失败: {}", e))?;
    }

    #[cfg(target_os = "linux")]
    {
        // Headless/容器环境无文件管理器，启动失败不应影响调用方
        if let Err(e) = std::process::Command::new("xdg-open").arg(&path).spawn() {
            modules::logger::log_warn(&format!(
                "[open_data_folder] xdg-open unavailable ({}); data dir: {}",
                e,
                path.display()
            ));
        }
    }

    Ok(())
}

/// 查询账号配额并同步到运行中的反代服务
pub async fn fetch_account_quota(
    proxy_state: &crate::runtime::proxy::state::ProxyServiceState,
    account_id: &str,
) -> Result<crate::models::QuotaData, String> {
    modules::logger::log_info(&format!("手动刷新配额请求: {}", account_id));
    let mut account = modules::load_account(account_id)?;

    // 单账号手动刷新（显式用户意图）：强制执行最新封禁探针
    let mut quota = modules::account::fetch_quota_with_retry_forced(&mut account)
        .await
        .map_err(|e| e.to_string())?;

    // 4. 更新账号配额
    modules::update_account_quota(account_id, quota.clone())?;

    quota.ensure_subscription_tier();

    // 5. 同步到运行中的反代服务（如果已启动，覆盖 instance 与 admin_server）
    for tm in proxy_state.active_token_managers().await {
        if quota.models.iter().any(|model| model.percentage > 0) {
            tm.clear_rate_limit_memory(account_id);
        }
        let _ = tm.reload_account(account_id).await;

        // Blend TokenManager lockout state only for models that are still 0%
        if let Some(reset_secs) = tm.get_rate_limit_reset_seconds(account_id) {
            if reset_secs > 0 {
                let reset_iso = chrono::DateTime::<chrono::Utc>::from_timestamp(
                    chrono::Utc::now().timestamp() + reset_secs as i64,
                    0,
                )
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();

                for model in &mut quota.models {
                    if model.percentage == 0 {
                        model.reset_time = reset_iso.clone();
                    }
                }
            }
        }
    }

    Ok(quota)
}

/// 批量异步导入账号（流式进度事件经事件抽象层下发）
pub async fn batch_import_accounts_logic(
    entries: Vec<crate::models::ImportAccountEntry>,
) -> Result<crate::models::BatchImportResult, String> {
    modules::account::batch_import_accounts_logic(entries).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_length_limit_is_enforced() {
        let err = update_account_label("nonexistent", "1234567890123456").unwrap_err();
        assert!(err.contains("15"));
    }

    #[test]
    fn label_accepts_cjk_within_limit() {
        // 15 个中文字符应通过长度校验（随后因账号不存在而失败）
        let err = update_account_label("nonexistent", "一二三四五六七八九十一二三四五").unwrap_err();
        assert!(err.contains("账号文件不存在"));
    }
}
