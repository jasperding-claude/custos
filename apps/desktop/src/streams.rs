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

    pub fn page(&self) -> u32 {
        self.state().page
    }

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

    pub fn reset(&self) {
        let mut state = self.state();
        state.page += 1;
        for (_, task) in state.open.drain() {
            task.abort();
        }
    }
}
