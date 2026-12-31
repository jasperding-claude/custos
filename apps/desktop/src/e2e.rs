use std::io::BufRead;
use tauri::WebviewWindow;

pub fn attach(window: WebviewWindow) {
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let (id, Some(script)) = (request["id"].clone(), request["script"].as_str()) else {
                continue;
            };
            let script = format!(
                "(() => {{ try {{ return {{ ok: true, value: ({script}) }} }} \
                 catch (e) {{ return {{ ok: false, value: String(e) }} }} }})()"
            );
            let _ = window.eval_with_callback(script, move |result| {
                let mut reply = serde_json::from_str(&result)
                    .ok()
                    .filter(serde_json::Value::is_object)
                    .unwrap_or_else(|| serde_json::json!({"ok":false,"value":"no result"}));
                reply["id"] = id.clone();
                println!("{reply}");
            });
        }
        tauri::Manager::app_handle(&window).exit(0);
    });
}
