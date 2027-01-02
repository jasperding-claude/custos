#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "e2e")]
mod e2e;
#[cfg(all(feature = "e2e", not(debug_assertions)))]
compile_error!("feature `e2e` must not be enabled in release builds");

fn main() -> std::process::ExitCode {
    #[cfg(feature = "e2e")]
    let attach = e2e::attach;
    #[cfg(not(feature = "e2e"))]
    let attach = drop;
    custos_desktop::run(
        tauri::Builder::default(),
        tauri::generate_context!(),
        attach,
    )
}

#[test]
fn bundled_window_security() {
    use serde_json::{Value, json};
    let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let app = &context.config().app;
    assert_eq!(app.windows.len(), 1);
    assert_eq!(app.windows[0].label, "main");
    assert!(!app.windows[0].create);
    let security = serde_json::to_value(&app.security).unwrap();
    assert_eq!(security["freezePrototype"], true);
    assert_eq!(security["capabilities"], json!(["main", "titlebar"]));
    assert_eq!(
        security["csp"],
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src ipc: http://ipc.localhost; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    let main: Value = serde_json::from_str(include_str!("../capabilities/main.json")).unwrap();
    let title: Value = serde_json::from_str(include_str!("../capabilities/titlebar.json")).unwrap();
    for capability in [&main, &title] {
        assert_eq!(capability["windows"], json!(["main"]));
        assert!(capability.get("remote").is_none());
    }
    assert_eq!(main["permissions"], json!([]));
    assert_eq!(title["platforms"], json!(["macOS"]));
    assert_eq!(
        title["permissions"],
        json!(["core:window:allow-start-dragging"])
    );
}
