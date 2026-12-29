//! 仅测试版包含：通过标准输入输出驱动界面，供 scripts/verify.sh 自动操作 App。
//! 不监听任何端口。启动 App 的进程才能写入其标准输入，因此不增加可被外部利用的入口。
use std::io::BufRead;
use tauri::WebviewWindow;

/// 每行一条 `{"id":1,"script":"表达式"}`，结果以 `{"id":1,"ok":true,"value":…}` 写回。
/// 标准输入关闭表示测试程序已退出，App 随之退出。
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
