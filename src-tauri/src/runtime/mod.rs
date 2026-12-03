//! 服务端运行时层：Headless 与 Desktop 共用的进程级生命周期编排。
//!
//! 依赖方向：`runtime` → 业务模块（`modules` / `proxy`）→ Tokio / 平台抽象。
//! `runtime` 不反向依赖 Tauri；Desktop 专属适配器通过 `feature = "desktop"` 门控。
//!
//! 桌面 UI 句柄不在此处定义类型别名：共享业务层不再接收任何 `AppHandle`，
//! 事件通过 [`events`] 抽象广播，Desktop 在启动时注入 Tauri sink。

pub mod cloudflared;
pub mod events;
pub mod proxy;
pub mod server;
pub mod shutdown;
