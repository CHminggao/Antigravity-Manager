//! 反代服务配置/诊断快照（Desktop 与 Headless 共用的只读查询）。
//!
//! 原实现位于 `commands/proxy.rs` 的 `#[tauri::command]` 中，
//! 管理 API（`proxy::server`）与 Tauri 命令都需要这些数据，故下沉到此。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubUpdateStatus {
    pub current: String,
    pub latest: Option<String>,
    pub update_available: bool,
}

/// 前端不再自行维护 150 / 210 / +45 / +60 / -30 一组常量，
/// 统一由后端 `upstream::client::calculate_first_byte_wait_secs` 计算后下发。
#[derive(serde::Serialize)]
pub struct FirstByteTimeouts {
    /// 常规文本
    pub text: u64,
    /// 图片
    pub image: u64,
    /// 视频
    pub video: u64,
    /// 辅助接口（标题生成等）
    pub aux: u64,
    /// 基准硬上限
    pub cap: u64,
}

/// 单个 body 样本在当前配置下实际生效的上传预算。
#[derive(serde::Serialize)]
pub struct EffectiveTimeoutSample {
    pub label: String,
    pub body_len: usize,
    pub upload_budget_secs: u64,
    pub large_body: bool,
    pub endpoint_attempt_limit: usize,
}

/// 超时配置的“配置值 + 生效值 + 来源”快照，供前端显示单一真源。
#[derive(serde::Serialize)]
pub struct EffectiveTimeoutConfig {
    pub upload: crate::proxy::config::UploadTimeoutConfig,
    pub stream: crate::proxy::config::StreamTimeoutConfig,
    /// 被环境变量覆盖的字段名（用于前端提示“界面值 ≠ 生效值”）。
    pub env_overridden: Vec<String>,
    pub samples: Vec<EffectiveTimeoutSample>,
    pub global_budget_secs: u64,
    pub replay_guard_threshold_mb: u64,
}

pub fn get_effective_timeout_config() -> EffectiveTimeoutConfig {
    use crate::proxy::upstream::client::{
        current_upload_throughput_bps, PayloadMediaKind, UpstreamClient,
    };

    let upload = crate::proxy::get_upload_timeout_config();
    let stream = crate::proxy::get_stream_timeout_config();
    let observed = current_upload_throughput_bps();

    let env_keys = [
        ("ANTIGRAVITY_TIMEOUT_CONNECT_SECS", "connect_secs"),
        ("ANTIGRAVITY_TIMEOUT_UPLOAD_MIN_MBPS", "min_upload_mbps"),
        (
            "ANTIGRAVITY_TIMEOUT_UPLOAD_EXTRA_WAIT_RATIO",
            "extra_wait_ratio",
        ),
        ("ANTIGRAVITY_TIMEOUT_UPLOAD_STALL_SECS", "stall_secs"),
        (
            "ANTIGRAVITY_TIMEOUT_LARGE_BODY_MB",
            "large_body_threshold_mb",
        ),
        (
            "ANTIGRAVITY_TIMEOUT_LARGE_BODY_ENDPOINT_ATTEMPTS",
            "large_body_endpoint_attempts",
        ),
        ("ANTIGRAVITY_TIMEOUT_TTFT_SECS", "initial_ttft_secs"),
        ("ANTIGRAVITY_TIMEOUT_TRANSITION_SECS", "transition_secs"),
        (
            "ANTIGRAVITY_TIMEOUT_STREAMING_SLIDING_SECS",
            "streaming_sliding_secs",
        ),
        (
            "ANTIGRAVITY_GATEWAY_REQUEST_BUDGET_SECS",
            "gateway_request_budget_secs",
        ),
    ];
    let env_overridden = env_keys
        .iter()
        .filter(|(key, _)| std::env::var(*key).is_ok())
        .map(|(_, field)| (*field).to_string())
        .collect();

    let samples = [
        ("512KB", 512 * 1024usize),
        ("1MB", 1024 * 1024usize),
        ("2MB", 2 * 1024 * 1024usize),
        ("8MB", 8 * 1024 * 1024usize),
        ("47MB", 47 * 1024 * 1024usize),
    ]
    .into_iter()
    .map(|(label, body_len)| {
        let plan = UpstreamClient::plan_upstream_timeouts_with_observed(
            PayloadMediaKind::TextChat,
            body_len,
            &upload,
            observed,
        );
        EffectiveTimeoutSample {
            label: label.to_string(),
            body_len,
            upload_budget_secs: plan.upload_budget_secs,
            large_body: plan.large_body,
            endpoint_attempt_limit: plan.endpoint_attempt_limit,
        }
    })
    .collect();

    EffectiveTimeoutConfig {
        upload,
        stream,
        env_overridden,
        samples,
        global_budget_secs: crate::proxy::pipeline::budget::gateway_request_budget_secs(),
        replay_guard_threshold_mb: (crate::proxy::pipeline::budget::replay_guard_threshold_bytes()
            / (1024 * 1024)) as u64,
    }
}

pub fn get_effective_first_byte_timeouts() -> FirstByteTimeouts {
    use crate::proxy::upstream::client::{PayloadMediaKind, UpstreamClient};

    let upload_cfg = crate::proxy::get_upload_timeout_config();
    let stream_cfg = crate::proxy::get_stream_timeout_config();
    let calc = |kind: PayloadMediaKind| {
        UpstreamClient::calculate_first_byte_wait_secs(kind, 0, &upload_cfg, &stream_cfg, 0, false)
    };

    FirstByteTimeouts {
        text: calc(PayloadMediaKind::TextChat),
        image: calc(PayloadMediaKind::Image),
        video: calc(PayloadMediaKind::Video),
        aux: calc(PayloadMediaKind::Other),
        cap: crate::proxy::upstream::client::MAX_FIRST_BYTE_BUDGET_SECS,
    }
}

/// 强制探测官方远程更新源并返回最新 Hub 指纹信息
pub async fn detect_remote_hub_fingerprint(
    custom_version: Option<String>,
    custom_cl: Option<String>,
    hub_platform: Option<String>,
) -> crate::modules::hub_version::HubFingerprint {
    crate::modules::hub_version::detect_and_update_hub_fingerprint_with(
        custom_version.as_deref(),
        custom_cl.as_deref(),
        hub_platform.as_deref(),
        true,
    )
    .await
}

pub fn get_hub_fingerprint() -> Result<crate::modules::hub_version::HubFingerprint, String> {
    Ok(crate::modules::hub_version::get_current_hub_fingerprint())
}

/// 检查官方 Hub 是否发布了比当前校准基线更新的版本。
pub async fn check_hub_update() -> HubUpdateStatus {
    let current = crate::modules::hub_version::get_current_hub_fingerprint().version;
    let latest = if crate::modules::hub_version::current_hub_platform() == "linux" {
        crate::modules::hub_version::fetch_latest_linux_hub_version(false).await
    } else {
        crate::modules::hub_version::fetch_remote_hub_release()
            .await
            .map(|release| release.version)
    };
    let update_available = latest.as_deref().is_some_and(|latest_version| {
        crate::constants::compare_semver(latest_version, &current) == std::cmp::Ordering::Greater
    });

    HubUpdateStatus {
        current,
        latest,
        update_available,
    }
}
