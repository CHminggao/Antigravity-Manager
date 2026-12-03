//! 用户令牌 Tauri 命令适配层。业务逻辑见 [`crate::modules::user_token_service`]。

#[cfg(feature = "desktop")]
use crate::modules::user_token_db::{
    TokenIpBinding, UserToken, UserTokenDetailedStats, UserTokenRankItem,
};
#[cfg(feature = "desktop")]
use crate::modules::user_token_service::{
    CreateTokenRequest, UpdateTokenRequest, UserTokenStats,
};

/// 列出所有令牌
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn list_user_tokens() -> Result<Vec<UserToken>, String> {
    crate::modules::user_token_service::list_user_tokens().await
}

/// 创建新令牌
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn create_user_token(request: CreateTokenRequest) -> Result<UserToken, String> {
    crate::modules::user_token_service::create_user_token(request).await
}

/// 更新令牌
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn update_user_token(id: String, request: UpdateTokenRequest) -> Result<(), String> {
    crate::modules::user_token_service::update_user_token(id, request).await
}

/// 删除令牌
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn delete_user_token(id: String) -> Result<(), String> {
    crate::modules::user_token_service::delete_user_token(id).await
}

/// 续期令牌
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn renew_user_token(id: String, expires_type: String) -> Result<(), String> {
    crate::modules::user_token_service::renew_user_token(id, expires_type).await
}

/// 获取令牌 IP 绑定
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_token_ip_bindings(token_id: String) -> Result<Vec<TokenIpBinding>, String> {
    crate::modules::user_token_service::get_token_ip_bindings(token_id).await
}

/// 获取简单的统计信息
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_user_token_summary() -> Result<UserTokenStats, String> {
    crate::modules::user_token_service::get_user_token_summary().await
}

/// 获取单个令牌的详细用量统计（走势、模型分布、IP）
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_user_token_stats(
    id: String,
    time_range: Option<String>,
) -> Result<UserTokenDetailedStats, String> {
    crate::modules::user_token_service::get_user_token_stats(id, time_range).await
}

/// 获取用户 Token 消耗排行榜
#[cfg(feature = "desktop")]
#[tauri::command]
pub async fn get_user_tokens_ranking(
    time_range: Option<String>,
    start_ts: Option<i64>,
) -> Result<Vec<UserTokenRankItem>, String> {
    crate::modules::user_token_service::get_user_tokens_ranking(time_range, start_ts).await
}
