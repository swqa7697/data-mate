//! One caller's cancellation signal, including any profile deadline.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
type Callback = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;
#[derive(Default)]
struct State {
    reason: Option<&'static str>,
    listeners: HashMap<u64, Callback>,
    next: u64,
}
#[derive(Default, Clone)]
pub struct Operation(Arc<Mutex<State>>);
pub(crate) struct Watch {
    op: Operation,
    id: u64,
    callback: Callback,
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.op.0.lock().unwrap().listeners.remove(&self.id);
        // Wait for an in-flight interruption before this lease can be reused.
        self.callback.lock().unwrap().take();
    }
}
impl Operation {
    pub fn cancel(&self) {
        self.stop("CANCELLED");
    }
    pub(crate) fn stop(&self, reason: &'static str) {
        let listeners = {
            let mut state = self.0.lock().unwrap();
            if state.reason.is_some() {
                return;
            }
            state.reason = Some(reason);
            std::mem::take(&mut state.listeners)
        };
        for cb in listeners.into_values() {
            if let Some(f) = cb.lock().unwrap().take() {
                f();
            }
        }
    }
    pub(crate) fn check(&self) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .reason
            .map_or(Ok(()), |e| Err(e.into()))
    }
    pub(crate) fn watch(&self, f: impl Fn() + Send + 'static) -> Result<Watch, String> {
        let mut state = self.0.lock().unwrap();
        if let Some(e) = state.reason {
            return Err(e.into());
        }
        state.next += 1;
        let id = state.next;
        let callback: Callback = Arc::new(Mutex::new(Some(Box::new(f))));
        state.listeners.insert(id, callback.clone());
        Ok(Watch {
            op: self.clone(),
            id,
            callback,
        })
    }

    pub(crate) fn timed<T>(
        &self,
        timeout: Option<Duration>,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.check()?;
        let Some(timeout) = timeout else {
            return f();
        };
        let deadline = Instant::now() + timeout;
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel::<()>();
            let timer = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    if matches!(
                        rx.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        self.stop("QUERY_TIMEOUT");
                    }
                })
                .map_err(|_| "RESOURCE_LIMIT")?;
            let result = f();
            drop(tx);
            timer.join().map_err(|_| "RESOURCE_LIMIT")?;
            self.check()?;
            if Instant::now() >= deadline {
                return Err("QUERY_TIMEOUT".into());
            }
            result
        })
    }
}
