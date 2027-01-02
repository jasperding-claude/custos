use super::{Db, Result, item, overview, sessions};
use crate::Context;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio::{
    sync::Mutex as AsyncMutex,
    time::{Duration, Instant, sleep_until},
};

const IDLE: Duration = Duration::from_secs(30);
type Slot = AsyncMutex<Option<(Instant, Db)>>;
const SIZE_TTL: Duration = Duration::from_secs(600);

struct Sizes {
    ctx: Context,
    result: OnceLock<(Instant, Vec<Value>)>,
}

#[derive(Default)]
pub struct Cache {
    sizes: Mutex<HashMap<i64, Weak<Sizes>>>,
    slots: Mutex<HashMap<i64, Weak<Slot>>>,
    sessions: Mutex<Vec<Weak<(String, u32)>>>,
}

impl Cache {
    fn slot(&self, id: i64) -> Arc<Slot> {
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slots.retain(|_, s| s.strong_count() > 0);
        let entry = slots.entry(id).or_default();
        if let Some(slot) = entry.upgrade() {
            return slot;
        }
        let slot = Arc::new(Slot::default());
        *entry = Arc::downgrade(&slot);
        slot
    }

    pub async fn open(&self, ctx: &Context) -> Result<Db> {
        let mut db = Db::open(ctx).await?;
        if !db.maria
            && let Some(id) = db.session()
        {
            let uuid = db.one("SELECT @@server_uuid").await?.unwrap_or_default();
            let identity = Arc::new((uuid, id));
            let mut list = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            list.retain(|s| s.strong_count() > 0);
            list.push(Arc::downgrade(&identity));
            db.identity = Some(identity);
        }
        Ok(db)
    }

    pub fn own(&self, db: &Db) -> Vec<u32> {
        let Some(me) = &db.identity else {
            return Vec::new();
        };
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|other| other.0 == me.0 && other.1 != me.1)
            .map(|other| other.1)
            .collect()
    }

    fn sizes(self: &Arc<Self>, id: i64, ctx: &Context) -> Vec<Value> {
        let mut entries = self
            .sizes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        entries.retain(|_, entry| entry.strong_count() > 0);
        let entry = entries.entry(id).or_default();
        let pending = vec![item("数据库大小", "统计中")];
        if let Some(old) = entry.upgrade()
            && Db::same(&old.ctx, ctx)
        {
            match old.result.get() {
                None => return pending,
                Some((expiry, items)) if *expiry > Instant::now() => {
                    let mut items = items.clone();
                    let age = (Instant::now() + SIZE_TTL - *expiry).as_secs() / 60;
                    items.push(item(
                        "大小统计时间",
                        match age {
                            0 => "刚刚".to_owned(),
                            n => format!("{n} 分钟前"),
                        },
                    ));
                    return items;
                }
                _ => (),
            }
        }
        let sizes = Arc::new(Sizes {
            ctx: ctx.clone(),
            result: OnceLock::new(),
        });
        *entry = Arc::downgrade(&sizes);
        let cache = self.clone();
        tokio::spawn(async move {
            let result = async {
                let mut db = cache.open(&sizes.ctx).await?;
                let result = overview::databases(&mut db).await;
                db.close().await;
                result
            }
            .await;
            let items = match result {
                Ok(items) => items,
                Err(e) => vec![item(
                    "数据库大小",
                    format!("统计失败，10 分钟后重试：{}", e.message),
                )],
            };
            let expiry = Instant::now() + SIZE_TTL;
            let _ = sizes.result.set((expiry, items));
            drop(cache);
            sleep_until(expiry).await;
            drop(sizes);
        });
        pending
    }

    pub async fn query(
        self: &Arc<Self>,
        ctx: &Context,
        name: &str,
        input: &Value,
        id: i64,
    ) -> Result {
        let slot = self.slot(id);
        let mut idle = slot.lock().await;
        let mut db = match idle.take() {
            Some((expires, mut db)) if expires > Instant::now() && db.matches(ctx) => {
                db.bind(ctx);
                db
            }
            _ => self.open(ctx).await?,
        };
        let output = loop {
            let result = match name {
                "overview" => {
                    let mut output = overview::overview(&mut db, true).await?;
                    if !db.lost
                        && !db.timed_out()
                        && let Some(items) = output["items"].as_array_mut()
                    {
                        items.extend(self.sizes(id, ctx));
                    }
                    Ok(output)
                }
                "sessions" => {
                    let own = self.own(&db);
                    sessions::list(&mut db, input, &own).await
                }
                _ => sessions::locks(&mut db).await,
            };
            if db.timed_out() {
                return Err(super::Fault::timeout());
            }
            if !db.lost {
                break result?;
            }
            if !db.reused {
                return Err(super::Fault::new("disconnected", "连接已断开"));
            }
            drop(db);
            db = self.open(ctx).await?;
        };
        Self::park(slot.clone(), idle, db);
        Ok(output)
    }

    fn park(slot: Arc<Slot>, mut idle: tokio::sync::MutexGuard<'_, Option<(Instant, Db)>>, db: Db) {
        if db.session().is_some() {
            let expires = Instant::now() + IDLE;
            *idle = Some((expires, db));
            drop(idle);
            tokio::spawn(async move {
                sleep_until(expires).await;
                let mut idle = slot.lock().await;
                if idle.as_ref().is_some_and(|(at, _)| *at == expires)
                    && let Some((_, mut db)) = idle.take()
                {
                    drop(idle);
                    db.close().await;
                }
            });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) async fn expiry(port: u16) {
        let ctx = Context::new(port);
        let cache = Arc::new(Cache::default());
        let slot = cache.slot(2);
        let mut db = ctx.db().await;
        db.close().await;
        Cache::park(slot.clone(), slot.lock().await, db);
        assert!(slot.lock().await.is_none());
        cache.sizes(1, &ctx);
        let old = cache.sizes.lock().unwrap()[&1].upgrade().unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        while old.result.get().is_none() {
            assert!(Instant::now() < until);
            tokio::task::yield_now().await;
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(121)).await;
        assert!(
            serde_json::json!(cache.sizes(1, &ctx))
                .to_string()
                .contains("分钟前")
        );
        tokio::time::advance(SIZE_TTL).await;
        tokio::task::yield_now().await;
        tokio::time::resume();
        assert_eq!(cache.sizes(1, &ctx)[0]["value"], "统计中");
        assert!(!Arc::ptr_eq(
            &old,
            &cache.sizes.lock().unwrap()[&1].upgrade().unwrap()
        ));
    }
}
