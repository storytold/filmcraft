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
    use std::collections::BTreeSet;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    use super::SecretStore;

    /// How long a caller waits for the store. A locked keyring may be asking for its password.
    #[cfg(all(feature = "publish", not(target_arch = "wasm32")))]
    pub const PATIENCE: Duration = Duration::from_secs(5);

    type Op = Box<dyn FnOnce(&dyn SecretStore) + Send>;

    /// What a read says of a key whose entry may not be what it was: see [`Queued`].
    const UNKNOWN: &str = "a YouTube credential could not be restored after a request ran late; sign out of YouTube, then sign in again";

    /// A store asked on one thread, in order, by callers who stop waiting after a while. The order
    /// is what makes giving up safe: whatever is asked next happens after the abandoned request.
    ///
    /// A given-up write or removal that can't be undone marks its key as unknown. Reads of a marked
    /// key fail with [`UNKNOWN`] until a write or removal of that key goes through: a sign-in or a
    /// sign-out does, and nothing else is trusted in the meantime.
    pub struct Queued {
        inner: Arc<dyn SecretStore>,
        patience: Duration,
        queue: Mutex<Option<Sender<Op>>>,
        unknown: Arc<Mutex<BTreeSet<String>>>,
    }

    impl Queued {
        pub fn new(inner: Arc<dyn SecretStore>, patience: Duration) -> Self {
            Self { inner, patience, queue: Mutex::new(None), unknown: Arc::default() }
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

        /// Wait for `answer`. If it is late, the request is marked as given up: the store skips it
        /// if it has not started, and undoes it if it has.
        fn await_or_give_up<T>(&self, answer: &Receiver<Result<T, String>>, given_up: &Mutex<bool>) -> Result<T, String> {
            if let Ok(done) = answer.recv_timeout(self.patience) {
                return done;
            }
            let mut flag = lock(given_up);
            if let Ok(done) = answer.try_recv() {
                return done;
            }
            *flag = true;
            Err("it did not answer; unlock it and try again".into())
        }
    }

    fn lock(given_up: &Mutex<bool>) -> MutexGuard<'_, bool> {
        given_up.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record whether `key`'s entry may differ from what its last caller left it as.
    fn mark_unknown(unknown: &Mutex<BTreeSet<String>>, key: &str, is_unknown: bool) {
        let mut keys = unknown.lock().unwrap_or_else(PoisonError::into_inner);
        if is_unknown {
            keys.insert(key.to_string());
        } else {
            keys.remove(key);
        }
    }

    /// Put `before` back under `key`. If the store won't take it, the entry goes: no account is
    /// better than one the user was told isn't signed in. `Err` if the entry is not what it was,
    /// even when the entry did go.
    fn undo(store: &dyn SecretStore, key: &str, before: Option<String>) -> Result<(), String> {
        match before {
            None => store.remove(key),
            Some(before) => match store.put(key, &before) {
                Ok(()) => Ok(()),
                Err(e) => Err(match store.remove(key) {
                    Ok(()) => e,
                    Err(r) => format!("{e}; {r}"),
                }),
            },
        }
    }

    /// Put back what a removal that was given up on took away. Nothing there before means nothing
    /// to restore. `Err` if the store won't take it back: the entry stays gone.
    fn restore(store: &dyn SecretStore, key: &str, before: Option<String>) -> Result<(), String> {
        match before {
            Some(before) => store.put(key, &before),
            None => Ok(()),
        }
    }

    impl SecretStore for Queued {
        /// Refused while the key is unknown (see [`Queued`]). The check runs in queue order, so a
        /// request given up on earlier has finished before it.
        fn get(&self, key: &str) -> Result<Option<String>, String> {
            let (key, unknown) = (key.to_string(), self.unknown.clone());
            self.ask(move |store| {
                let is_unknown = unknown.lock().unwrap_or_else(PoisonError::into_inner).contains(&key);
                if is_unknown {
                    return Err(UNKNOWN.into());
                }
                store.get(&key)
            })
        }

        /// A write that is given up on may still land later, after the caller said it failed. It is
        /// then undone: the entry goes back to what it was. If that fails, the key is unknown.
        fn put(&self, key: &str, value: &str) -> Result<(), String> {
            let given_up = Arc::new(Mutex::new(false));
            let (reply, answer) = channel();
            let (k, v, dropped) = (key.to_string(), value.to_string(), given_up.clone());
            let unknown = self.unknown.clone();
            self.send(Box::new(move |store| {
                if *lock(&dropped) {
                    return;
                }
                let done = store.get(&k).and_then(|before| store.put(&k, &v).map(|()| before));
                // Held while answering, so the caller has either given up by now or takes the answer.
                let dropped = lock(&dropped);
                match done {
                    Ok(before) if *dropped => {
                        let undone = undo(store, &k, before);
                        if let Err(e) = &undone {
                            log::warn!("a credential that was written too late could not be restored: {e}");
                        }
                        mark_unknown(&unknown, &k, undone.is_err());
                    }
                    done => {
                        if done.is_ok() {
                            mark_unknown(&unknown, &k, false);
                        }
                        let _ = reply.send(done.map(drop));
                    }
                }
            }))?;
            self.await_or_give_up(&answer, &given_up)
        }

        /// A removal that is given up on may still land later, after the caller said it failed. It
        /// is then undone: the entry goes back to what it was. If that fails, the key is unknown.
        fn remove(&self, key: &str) -> Result<(), String> {
            let given_up = Arc::new(Mutex::new(false));
            let (reply, answer) = channel();
            let (k, dropped) = (key.to_string(), given_up.clone());
            let unknown = self.unknown.clone();
            self.send(Box::new(move |store| {
                if *lock(&dropped) {
                    return;
                }
                let done = store.get(&k).and_then(|before| store.remove(&k).map(|()| before));
                // Held while answering, so the caller has either given up by now or takes the answer.
                let dropped = lock(&dropped);
                match done {
                    Ok(before) if *dropped => {
                        let restored = restore(store, &k, before);
                        if let Err(e) = &restored {
                            log::warn!("a credential that was removed too late is still missing: {e}");
                        }
                        mark_unknown(&unknown, &k, restored.is_err());
                    }
                    done => {
                        if done.is_ok() {
                            mark_unknown(&unknown, &k, false);
                        }
                        let _ = reply.send(done.map(drop));
                    }
                }
            }))?;
            self.await_or_give_up(&answer, &given_up)
        }
    }
}
