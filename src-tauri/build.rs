fn main() {
    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }

    // Tauri 资源/图标/权限清单构建仅桌面端需要；Headless 构建跳过，
    // 因此不需要 GTK/WebKit 开发包，也不依赖 tauri.conf.json 与 capabilities。
    #[cfg(feature = "desktop")]
    tauri_build::build();
}
