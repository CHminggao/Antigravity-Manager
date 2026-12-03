//! 前端事件抽象。
//!
//! 业务层（`modules/*`、`proxy/*`）通过 [`emit`] 广播事件，不直接接触 Tauri。
//! Desktop 在启动时注入 Tauri 适配器，Headless 不注入——事件被静默丢弃，
//! 业务逻辑与事件发送本身保持完全一致。

use once_cell::sync::OnceCell;

type EventSink = Box<dyn Fn(&str, serde_json::Value) + Send + Sync>;

static EVENT_SINK: OnceCell<EventSink> = OnceCell::new();

/// 注册事件接收端（进程内仅首次生效）。Desktop 在 `setup` 中调用。
pub fn set_event_sink(sink: EventSink) {
    let _ = EVENT_SINK.set(sink);
}

/// 是否已注册事件接收端（Headless 恒为 false）。
pub fn has_sink() -> bool {
    EVENT_SINK.get().is_some()
}

/// 广播事件。无接收端时静默返回。
pub fn emit<P: serde::Serialize>(event: &str, payload: P) {
    if let Some(sink) = EVENT_SINK.get() {
        if let Ok(value) = serde_json::to_value(payload) {
            sink(event, value);
        }
    }
}

/// 广播无负载事件。
pub fn emit_empty(event: &str) {
    emit(event, serde_json::Value::Null);
}

#[cfg(feature = "desktop")]
pub use tauri_sink::init_tauri_sink;

#[cfg(feature = "desktop")]
mod tauri_sink {
    use tauri::Emitter;

    /// 把 Tauri `AppHandle` 注册为全局事件接收端。
    pub fn init_tauri_sink(app: tauri::AppHandle) {
        super::set_event_sink(Box::new(move |event, payload| {
            let _ = app.emit(event, payload);
        }));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn emit_without_sink_is_noop() {
        // 未注册接收端时不应 panic，也不能产生副作用
        super::emit("test://event", serde_json::json!({"a": 1}));
        super::emit_empty("test://empty");
        assert!(!super::has_sink());
    }
}
