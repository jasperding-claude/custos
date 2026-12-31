use super::*;
use custos_platform::{KeyError, KeyProvider, MasterKey};
use custos_protocol::Secret;
use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};
use tokio::sync::Mutex;

type Loaded = std::result::Result<Arc<MasterKey>, KeyError>;
type Flight = watch::Receiver<Option<Loaded>>;
pub(super) const VERSION: i64 = 1;

pub(super) struct Keys {
    provider: Arc<dyn KeyProvider>,
    account: String,
    verifier: Option<Vec<u8>>,
    existing: bool,
    flight: Mutex<Option<Flight>>,
    timeout: Duration,
}

impl Keys {
    pub async fn new(
        db: &mut sqlx::SqliteConnection,
        provider: Arc<dyn KeyProvider>,
    ) -> Result<Self> {
        let (account, verifier, existing) = sqlx::query_as(
            "SELECT account,verifier,EXISTS(SELECT 1 FROM connection_secrets)
             FROM master_keys WHERE version=1",
        )
        .fetch_one(db)
        .await?;
        Ok(Self {
            provider,
            account,
            verifier,
            existing,
            flight: Mutex::default(),
            timeout: Duration::from_secs(60),
        })
    }
    fn load(&self) -> Loaded {
        let key = match self.provider.read(&self.account)? {
            Some(v) => v,
            None if self.existing || self.verifier.is_some() => return Err(KeyError::Missing),
            None => {
                let mut key = MasterKey::new([0; 32]);
                let filled = SystemRandom::new().fill(key.expose_mut());
                filled.map_err(|_| KeyError::Unavailable)?;
                self.provider.create(&self.account, &key)?;
                key
            }
        };
        if let Some(expected) = &self.verifier {
            hmac::verify(&verification_key(&key), self.account.as_bytes(), expected)
                .map_err(|_| KeyError::Mismatch)?;
        } else if self.existing {
            return Err(KeyError::Mismatch);
        }
        Ok(Arc::new(key))
    }
    pub async fn cached(&self) -> bool {
        self.flight
            .lock()
            .await
            .as_ref()
            .is_some_and(|rx| matches!(&*rx.borrow(), Some(Ok(_))))
    }

    pub async fn get(self: &Arc<Self>) -> Result<Arc<MasterKey>> {
        let mut slot = self.flight.lock().await;
        let mut rx = match slot.as_ref() {
            Some(rx) => rx.clone(),
            None => {
                let (tx, rx) = watch::channel(None);
                *slot = Some(rx.clone());
                let keys = self.clone();
                tokio::spawn(async move {
                    let source = keys.clone();
                    let result = tokio::task::spawn_blocking(move || source.load())
                        .await
                        .unwrap_or(Err(KeyError::Unavailable));
                    if result.is_err() {
                        *keys.flight.lock().await = None;
                    }
                    tx.send_replace(Some(result));
                });
                rx
            }
        };
        drop(slot);
        let waited = tokio::time::timeout(self.timeout, rx.wait_for(Option::is_some)).await;
        let loaded = waited.map_err(|_| KeyError::Unavailable)?;
        let loaded = loaded.map_err(|_| KeyError::Unavailable)?.clone();
        Ok(loaded.ok_or(KeyError::Unavailable)??)
    }
}

fn verification_key(key: &MasterKey) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, key.expose())
}

pub(super) fn verifier(key: &MasterKey, account: &str) -> Vec<u8> {
    hmac::sign(&verification_key(key), account.as_bytes())
        .as_ref()
        .to_vec()
}

fn cipher(key: &MasterKey) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key.expose())
        .map(aead::LessSafeKey::new)
        .map_err(|_| TaskError::Cipher)
}

fn aad(id: i64, field: &str, version: i64) -> aead::Aad<String> {
    aead::Aad::from(format!("{id}:{version}:{field}"))
}

pub(super) fn encrypt(
    key: &MasterKey,
    id: i64,
    field: &str,
    value: &Secret,
) -> Result<([u8; 12], Vec<u8>)> {
    let mut nonce = [0; 12];
    let filled = SystemRandom::new().fill(&mut nonce);
    filled.map_err(|_| TaskError::Cipher)?;
    let mut data = Secret::new(value.expose().as_bytes().to_vec());
    let sealed = cipher(key)?.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aad(id, field, VERSION),
        data.expose_mut(),
    );
    sealed.map_err(|_| TaskError::Cipher)?;
    Ok((nonce, std::mem::take(data.expose_mut())))
}

pub(super) fn decrypt(
    key: &MasterKey,
    id: i64,
    field: &str,
    version: i64,
    nonce: &[u8],
    ciphertext: Vec<u8>,
) -> Result<Secret> {
    let mut data = Secret::new(ciphertext);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| TaskError::Cipher)?;
    let bytes = cipher(key)?
        .open_in_place(nonce, aad(id, field, version), data.expose_mut())
        .map_err(|_| TaskError::Cipher)?;
    let text = std::str::from_utf8(bytes).map_err(|_| TaskError::Cipher)?;
    Ok(Secret::new(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn ciphertext_is_bound_to_id_field_and_version() -> Result<()> {
        let key = MasterKey::new([5; 32]);
        let secret = Secret::new("private".into());
        let (nonce, bytes) = encrypt(&key, 1, "password", &secret)?;
        assert_ne!(nonce, encrypt(&key, 1, "password", &secret)?.0);
        assert!(
            decrypt(&key, 1, "password", 1, &nonce, bytes.clone())?.expose() == secret.expose()
        );
        for (id, field, version) in [(2, "password", 1), (1, "token", 1), (1, "password", 2)] {
            assert!(matches!(
                decrypt(&key, id, field, version, &nonce, bytes.clone()),
                Err(TaskError::Cipher)
            ));
        }
        Ok(())
    }

    struct Mock {
        calls: AtomicUsize,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
        started: tokio::sync::Notify,
    }
    impl KeyProvider for Mock {
        fn read(&self, _: &str) -> std::result::Result<Option<MasterKey>, KeyError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                self.started.notify_one();
                let release = self.release.lock().unwrap();
                release.recv_timeout(Duration::from_secs(5)).unwrap();
                Err(KeyError::Unavailable)
            } else if n == 1 {
                Ok(None)
            } else {
                Ok(Some(MasterKey::new([n as u8; 32])))
            }
        }
        fn create(&self, _: &str, _: &MasterKey) -> std::result::Result<(), KeyError> {
            Err(KeyError::File)
        }
    }

    #[tokio::test]
    async fn shared_timeout_retry_and_cache() -> std::result::Result<(), Box<dyn std::error::Error>>
    {
        let (send, release) = std::sync::mpsc::channel();
        let provider = Arc::new(Mock {
            calls: 0.into(),
            release: std::sync::Mutex::new(release),
            started: Default::default(),
        });
        let keys = Arc::new(Keys {
            provider: provider.clone(),
            account: "db".into(),
            existing: true,
            verifier: Some(verifier(&MasterKey::new([3; 32]), "db")),
            flight: Mutex::default(),
            timeout: Duration::from_millis(100),
        });
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
        let (a, b, _) = tokio::join!(
            keys.get(),
            keys.get(),
            tokio::time::timeout(Duration::from_secs(2), provider.started.notified())
        );
        for result in [a, b, keys.get().await] {
            assert!(matches!(result, Err(TaskError::Key(KeyError::Unavailable))))
        }
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        let mut pending = keys.flight.lock().await.clone().ok_or("missing read")?;
        send.send(())?;
        assert!(matches!(
            &*pending.wait_for(Option::is_some).await?,
            Some(Err(KeyError::Unavailable))
        ));
        assert!(matches!(
            keys.get().await,
            Err(TaskError::Key(KeyError::Missing))
        ));
        assert!(matches!(
            keys.get().await,
            Err(TaskError::Key(KeyError::Mismatch))
        ));
        assert!(Arc::ptr_eq(&keys.get().await?, &keys.get().await?));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 4);

        let load = |existing, calls: usize| {
            provider.calls.store(calls, Ordering::SeqCst);
            let keys = Keys {
                provider: provider.clone(),
                account: "db".into(),
                existing,
                verifier: None,
                flight: Mutex::default(),
                timeout: Duration::from_secs(1),
            };
            keys.load().err()
        };
        assert_eq!(load(false, 1), Some(KeyError::File));
        assert_eq!(load(true, 2), Some(KeyError::Mismatch));
        assert_eq!(load(false, 2), None);
        Ok(())
    }
}
