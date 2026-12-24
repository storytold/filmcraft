//! Where publishing keeps its credentials: the operating system's credential store, through
//! `craft-suite-account` (Windows Credential Manager, the macOS Keychain, a Secret Service on
//! Linux). There is no file to fall back to: without a store, nothing is kept.
//!
//! The desktop app turns the system's store on at start-up ([`use_system`]). Anything else, tests
//! included, has no store unless it brings one ([`super::State::set_secrets`]).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

/// A store of named secrets. No error text quotes a secret.
pub trait SecretStore: Send + Sync {
    /// The secret kept under `key`, if any.
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    /// Keep `value` under `key`, replacing what was there.
    fn put(&self, key: &str, value: &str) -> Result<(), String>;
    /// Forget `key`. Already gone is success.
    fn remove(&self, key: &str) -> Result<(), String>;
}

/// Secrets in memory, gone with the store: for tests, which must not touch the user's own.
#[derive(Default)]
pub struct MemoryStore {
    entries: Mutex<BTreeMap<String, String>>,
}

impl SecretStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.entries.lock().unwrap_or_else(PoisonError::into_inner).get(key).cloned())
    }

    fn put(&self, key: &str, value: &str) -> Result<(), String> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner).insert(key.into(), value.into());
        Ok(())
    }

    fn remove(&self, key: &str) -> Result<(), String> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
        Ok(())
    }
}

#[cfg(all(feature = "publish", not(target_arch = "wasm32")))]
mod system {
    use std::sync::{Arc, OnceLock};

    use craft_suite_account::{Keychain, Secret, TokenStore};

    use super::{SecretStore, queued::Queued};

    static SYSTEM: OnceLock<Arc<dyn SecretStore>> = OnceLock::new();

    /// The suite's keychain service. Only named entries are used, not the suite's account list: a
    /// YouTube account is not a sign-in to the suite.
    struct Suite;

    impl SecretStore for Suite {
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            Ok(Keychain.get(key)?.map(|secret| secret.expose().to_string()))
        }

        fn put(&self, key: &str, value: &str) -> Result<(), String> {
            Keychain.put(key, &Secret::new(value))
        }

        fn remove(&self, key: &str) -> Result<(), String> {
            Keychain.remove(key)
        }
    }

    /// Keep this process's publishing credentials in the operating system's credential store. The
    /// app calls it once at start-up; the store itself is first reached when it is needed.
    pub fn use_system() {
        SYSTEM.get_or_init(|| Arc::new(Queued::new(Arc::new(Suite), super::queued::PATIENCE)));
    }

    pub(crate) fn system() -> Option<Arc<dyn SecretStore>> {
        SYSTEM.get().cloned()
    }
}

#[cfg(all(feature = "publish", not(target_arch = "wasm32")))]
pub(crate) use system::system;
#[cfg(all(feature = "publish", not(target_arch = "wasm32")))]
pub use system::use_system;

#[cfg(not(all(feature = "publish", not(target_arch = "wasm32"))))]
pub(crate) fn system() -> Option<std::sync::Arc<dyn SecretStore>> {
    None
}

#[cfg(any(test, all(feature = "publish", not(target_arch = "wasm32"))))]
pub(crate) mod queued {
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use super::SecretStore;

    /// How long a caller waits for the store. A locked keyring may be asking for its password.
    #[cfg(all(feature = "publish", not(target_arch = "wasm32")))]
    pub const PATIENCE: Duration = Duration::from_secs(5);

    type Op = Box<dyn FnOnce(&dyn SecretStore) + Send>;

    /// A store asked on one thread, in order, by callers who stop waiting after a while. The order
    /// is what makes giving up safe: whatever is asked next happens after the abandoned request.
    pub struct Queued {
        inner: Arc<dyn SecretStore>,
        patience: Duration,
        queue: Mutex<Option<Sender<Op>>>,
    }

    impl Queued {
        pub fn new(inner: Arc<dyn SecretStore>, patience: Duration) -> Self {
            Self { inner, patience, queue: Mutex::new(None) }
        }

        fn send(&self, op: Op) -> Result<(), String> {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            let sender = match queue.take() {
                Some(sender) => sender,
                None => {
                    let (sender, ops) = channel::<Op>();
                    let inner = self.inner.clone();
                    std::thread::Builder::new()
                        .name("filmcraft-credentials".into())
                        .spawn(move || ops.into_iter().for_each(|op| op(&*inner)))
                        .map_err(|e| format!("can't reach the credential store: {e}"))?;
                    sender
                }
            };
            // A thread that has ended is not put back: the next request starts another.
            sender.send(op).map_err(|_| "the credential store stopped answering".to_string())?;
            *queue = Some(sender);
            Ok(())
        }

        fn ask<T: Send + 'static>(&self, op: impl FnOnce(&dyn SecretStore) -> Result<T, String> + Send + 'static) -> Result<T, String> {
            let (reply, answer) = channel();
            self.send(Box::new(move |store| {
                let _ = reply.send(op(store));
            }))?;
            answer.recv_timeout(self.patience).map_err(|_| "it did not answer; unlock it and try again".to_string())?
        }
    }

    impl SecretStore for Queued {
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            let key = key.to_string();
            self.ask(move |store| store.get(&key))
        }

        /// A write that is given up on may still land later, after the caller said it failed. The
        /// removal queued behind it takes it out again.
        fn put(&self, key: &str, value: &str) -> Result<(), String> {
            let (reply, answer) = channel();
            let (k, v) = (key.to_string(), value.to_string());
            self.send(Box::new(move |store| {
                let _ = reply.send(store.put(&k, &v));
            }))?;
            match answer.recv_timeout(self.patience) {
                Ok(done) => done,
                Err(_) => {
                    let key = key.to_string();
                    self.send(Box::new(move |store| {
                        let _ = store.remove(&key);
                    }))?;
                    Err("it did not answer; unlock it and try again".into())
                }
            }
        }

        fn remove(&self, key: &str) -> Result<(), String> {
            let key = key.to_string();
            self.ask(move |store| store.remove(&key))
        }
    }
}
