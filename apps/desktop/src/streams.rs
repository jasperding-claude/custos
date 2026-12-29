//! 页面打开的事件流。页面重新加载或关闭时必须全部断开，否则会一直占用连接。
use std::{collections::HashMap, sync::Mutex};
use tokio::task::AbortHandle;

#[derive(Default)]
pub struct Streams(Mutex<State>);

#[derive(Default)]
struct State {
    next: u32,
    page: u32,
    open: HashMap<u32, AbortHandle>,
}

impl Streams {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 当前页面的编号，在建立连接之前取得。
    pub fn page(&self) -> u32 {
        self.state().page
    }

    /// 登记转发任务。建立连接期间页面已经重新加载时立即终止并返回 None。
    pub fn register(&self, page: u32, task: AbortHandle) -> Option<u32> {
        let mut state = self.state();
        if state.page != page {
            task.abort();
            return None;
        }
        state.open.retain(|_, task| !task.is_finished());
        state.next += 1;
        let id = state.next;
        state.open.insert(id, task);
        Some(id)
    }

    pub fn close(&self, id: u32) {
        if let Some(task) = self.state().open.remove(&id) {
            task.abort();
        }
    }

    /// 页面切换，断开旧页面的全部事件流。
    pub fn reset(&self) {
        let mut state = self.state();
        state.page += 1;
        for (_, task) in state.open.drain() {
            task.abort();
        }
    }
}
