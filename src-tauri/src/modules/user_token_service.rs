//! 用户令牌（API Key）管理业务逻辑。
//!
//! 原实现位于 `commands/user_token.rs` 并带 `#[tauri::command]`；
//! 该文件仅剩 Tauri 适配器，共享逻辑集中在此，供管理 API 与命令层共用。
//! 函数为 `async` 以便与既有调用点（`proxy::server` 与命令层）保持一致。

use crate::models::account::ModelAccessRule;
use crate::modules::user_token_db::{
    self, TokenIpBinding, UserToken, UserTokenDetailedStats, UserTokenRankItem,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct CreateTokenRequest {
    pub username: String,
    pub expires_type: String,
    pub description: Option<String>,
    pub max_ips: i32,
    pub curfew_start: Option<String>,
    pub curfew_end: Option<String>,
    pub custom_expires_at: Option<i64>, // 自定义过期时间戳 (秒)
    #[serde(default)]
    pub allowed_account_ids: Option<Vec<String>>,
    #[serde(default)]
    pub model_access: Option<ModelAccessRule>,
}

fn deserialize_double_option_accounts<'de, D>(
    deserializer: D,
) -> Result<Option<Option<Vec<String>>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<Vec<String>>::deserialize(deserializer)?;
    Ok(Some(user_token_db::normalize_allowed_account_ids(opt)))
}

fn deserialize_double_option_model_access<'de, D>(
    deserializer: D,
) -> Result<Option<Option<ModelAccessRule>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<ModelAccessRule>::deserialize(deserializer)?;
    Ok(Some(user_token_db::normalize_model_access(opt)))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UpdateTokenRequest {
    pub username: Option<String>,
    pub description: Option<String>,
    pub enabled: Option<bool>,
    pub max_ips: Option<i32>,
    pub curfew_start: Option<Option<String>>,
    pub curfew_end: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option_accounts")]
    pub allowed_account_ids: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "deserialize_double_option_model_access")]
    pub model_access: Option<Option<ModelAccessRule>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UserTokenStats {
    pub total_tokens: usize,
    pub active_tokens: usize,
    pub total_users: usize,
    pub today_requests: i64,
}

/// 列出所有令牌
pub async fn list_user_tokens() -> Result<Vec<UserToken>, String> {
    user_token_db::list_tokens()
}

/// 创建新令牌
pub async fn create_user_token(request: CreateTokenRequest) -> Result<UserToken, String> {
    user_token_db::create_token(
        request.username,
        request.expires_type,
        request.description,
        request.max_ips,
        request.curfew_start,
        request.curfew_end,
        request.custom_expires_at,
        request.allowed_account_ids,
        request.model_access,
    )
}

/// 更新令牌
pub async fn update_user_token(id: String, request: UpdateTokenRequest) -> Result<(), String> {
    user_token_db::update_token(
        &id,
        request.username,
        request.description,
        request.enabled,
        request.max_ips,
        request.curfew_start,
        request.curfew_end,
        request.allowed_account_ids,
        request.model_access,
    )
}

/// 删除令牌
pub async fn delete_user_token(id: String) -> Result<(), String> {
    user_token_db::delete_token(&id)
}

/// 续期令牌
pub async fn renew_user_token(id: String, expires_type: String) -> Result<(), String> {
    user_token_db::renew_token(&id, &expires_type)
}

/// 获取令牌 IP 绑定
pub async fn get_token_ip_bindings(token_id: String) -> Result<Vec<TokenIpBinding>, String> {
    user_token_db::get_token_ips(&token_id)
}

/// 获取简单的统计信息
pub async fn get_user_token_summary() -> Result<UserTokenStats, String> {
    let tokens = user_token_db::list_tokens()?;
    let active_tokens = tokens.iter().filter(|t| t.enabled).count();

    // 统计唯一用户
    let mut users = std::collections::HashSet::new();
    for t in &tokens {
        users.insert(t.username.clone());
    }

    let today_requests = user_token_db::count_today_requests()?;

    Ok(UserTokenStats {
        total_tokens: tokens.len(),
        active_tokens,
        total_users: users.len(),
        today_requests,
    })
}

/// 获取单个令牌的详细用量统计（走势、模型分布、IP）
pub async fn get_user_token_stats(
    id: String,
    time_range: Option<String>,
) -> Result<UserTokenDetailedStats, String> {
    let range = time_range.unwrap_or_else(|| "7d".to_string());
    user_token_db::get_token_detailed_stats(&id, &range)
}

/// 获取用户 Token 消耗排行榜
pub async fn get_user_tokens_ranking(
    time_range: Option<String>,
    start_ts: Option<i64>,
) -> Result<Vec<UserTokenRankItem>, String> {
    let range = time_range.unwrap_or_else(|| "all".to_string());
    user_token_db::get_user_tokens_ranking(&range, start_ts)
}
