//! Lazy profile pools. Each active operation owns one physical connection.
use super::{Admission, Operation};
use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

const MAX_POOLS: usize = 16;
const MAX_SLOTS: usize = 8;
const APPROVAL_TTL: Duration = Duration::from_secs(30 * 60);
pub type Result<T> = std::result::Result<T, String>;

pub trait Physical: Send + 'static {
    fn reusable(&self) -> bool;
    fn authorize(&mut self) -> Result<()>;
    fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync>;
}

struct Idle<C> {
    conn: C,
    approved_until: Option<Instant>,
}
type Interrupt = Arc<dyn Fn() + Send + Sync>;
type Audit = Arc<OnceLock<Result<()>>>;

struct Group<C> {
    generation: u64,
    fingerprint: [u8; 32],
    users: usize,
    idle_until: Option<Instant>,
    idle: Vec<Idle<C>>,
    slots: usize,
    live: usize,
    per_connection: bool,
    active: HashMap<u64, Interrupt>,
    approved_until: Option<Instant>,
    audit: Option<Audit>,
}
struct State<C> {
    pools: HashMap<String, Group<C>>,
    next: u64,
    closed: bool,
    epoch: u64,
}
struct Shared<C> {
    state: Mutex<State<C>>,
    changed: Condvar,
}
pub struct Registry<C: Physical> {
    shared: Arc<Shared<C>>,
    admission: Arc<Admission>,
    idle_ttl: Duration,
    pub(super) key: data_mate_cursor::Key,
}

impl<C: Physical> Registry<C> {
    pub fn new(idle_ttl: Duration) -> Result<Self> {
        Self::with_gate(Arc::new(Admission::default()), idle_ttl)
    }
    fn with_gate(admission: Arc<Admission>, idle_ttl: Duration) -> Result<Self> {
        let key = data_mate_cursor::Key::new()?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                pools: HashMap::new(),
                next: 0,
                closed: false,
                epoch: 0,
            }),
            changed: Condvar::new(),
        });
        let worker = shared.clone();
        thread::Builder::new()
            .name("database-pool-retirement".into())
            .spawn(move || {
                let mut state = worker.state.lock().unwrap();
                while !state.closed {
                    let next = state
                        .pools
                        .iter()
                        .filter_map(|(id, p)| Some((id.clone(), p.idle_until?)))
                        .min_by_key(|(_, t)| *t);
                    match next {
                        Some((id, until)) => {
                            if let Some(left) = until.checked_duration_since(Instant::now()) {
                                (state, _) = worker.changed.wait_timeout(state, left).unwrap();
                            } else {
                                let retired = state.pools.remove(&id);
                                drop(state);
                                drop(retired);
                                state = worker.state.lock().unwrap();
                            }
                        }
                        None => state = worker.changed.wait(state).unwrap(),
                    }
                }
            })
            .map_err(|_| "RESOURCE_LIMIT")?;
        Ok(Self {
            shared,
            key,
            admission,
            idle_ttl,
        })
    }
    pub fn isolated(&self) -> Result<Self> {
        if self.shared.state.lock().unwrap().closed {
            return Err("SERVICE_UNAVAILABLE".into());
        }
        Self::with_gate(self.admission.clone(), self.idle_ttl)
    }
    pub fn epoch(&self) -> u64 {
        self.shared.state.lock().unwrap().epoch
    }
    pub fn invalidate(&self, id: &str) {
        let retired = {
            let mut state = self.shared.state.lock().unwrap();
            state.epoch = state.epoch.wrapping_add(1);
            let retired = state.pools.remove(id);
            self.shared.changed.notify_all();
            retired
        };
        Self::interrupt(retired);
    }
    pub fn close(&self) {
        let pools = {
            let mut state = self.shared.state.lock().unwrap();
            state.closed = true;
            self.shared.changed.notify_all();
            std::mem::take(&mut state.pools)
        };
        Self::interrupt(pools.into_values());
    }
    fn interrupt(groups: impl IntoIterator<Item = Group<C>>) {
        for group in groups {
            for cancel in group.active.into_values() {
                cancel();
            }
        }
    }

    /// Open lazily and audit eligible sessions. An operation owns its session until cleanup finishes.
    pub fn with_connection<T>(
        &self,
        op: &Operation,
        id: &str,
        fingerprint: [u8; 32],
        per_connection: bool,
        open: impl FnOnce() -> Result<C>,
        run: impl FnOnce(&mut C) -> Result<T>,
    ) -> Result<T> {
        let mut ticket = self.admission.request().ok_or("RESOURCE_LIMIT")?;
        ticket.acquire(op)?;
        let shared = &self.shared;
        let wake = shared.clone();
        let _wake = op.watch(move || {
            let _guard = wake.state.lock().unwrap();
            wake.changed.notify_all();
        })?;
        let mut state = shared.state.lock().unwrap();
        if state.closed {
            return Err("SERVICE_UNAVAILABLE".into());
        }
        let mut retired = None;
        if state
            .pools
            .get(id)
            .is_some_and(|p| p.fingerprint != fingerprint || p.per_connection != per_connection)
        {
            retired = state.pools.remove(id);
        }
        if !state.pools.contains_key(id) {
            if state.pools.len() >= MAX_POOLS {
                let victim = state
                    .pools
                    .iter()
                    .find(|(_, p)| p.users == 0)
                    .map(|(id, _)| id.clone())
                    .ok_or("RESOURCE_LIMIT")?;
                retired = state.pools.remove(&victim);
            }
            state.next += 1;
            let generation = state.next;
            state.pools.insert(
                id.into(),
                Group {
                    generation,
                    fingerprint,
                    users: 0,
                    idle_until: None,
                    idle: vec![],
                    slots: 0,
                    live: 0,
                    per_connection,
                    active: HashMap::new(),
                    approved_until: None,
                    audit: None,
                },
            );
        }
        state.next += 1;
        let lease = state.next;
        let p = state.pools.get_mut(id).unwrap();
        p.users += 1;
        let operation = op.clone();
        p.active.insert(lease, Arc::new(move || operation.cancel()));
        p.idle_until = None;
        let generation = p.generation;
        if retired.is_some() {
            shared.changed.notify_all();
            drop(state);
            Self::interrupt(retired);
            state = shared.state.lock().unwrap();
        }
        let mut discard = Vec::new();
        let idle = loop {
            let p = state
                .pools
                .get_mut(id)
                .filter(|p| p.generation == generation)
                .ok_or("CANCELLED")?;
            if let Err(e) = op.check() {
                p.active.remove(&lease);
                p.users -= 1;
                if p.users == 0 {
                    p.idle_until = Some(Instant::now() + self.idle_ttl);
                }
                shared.changed.notify_all();
                return Err(e);
            }
            if p.slots < MAX_SLOTS {
                p.slots += 1;
                let mut i = 0;
                while i < p.idle.len() {
                    if p.idle[i].conn.reusable() {
                        i += 1;
                    } else {
                        discard.push(p.idle.swap_remove(i));
                        p.live -= 1;
                    }
                }
                if p.live == 0 {
                    p.approved_until = None;
                }
                break p.idle.pop();
            }
            state = shared.changed.wait(state).unwrap();
        };
        drop(state);
        drop(discard);
        let opened = idle.is_none();
        let mut registered = !opened;
        let mut item = None;
        let mut active_watch = None;
        let result = (|| {
            let session = match idle {
                Some(c) => c,
                None => Idle {
                    conn: open()?,
                    approved_until: None,
                },
            };
            item = Some(session);
            let c = item.as_mut().unwrap();
            let interrupt = c.conn.interrupt();
            active_watch = Some(op.watch(move || interrupt())?);
            let mut state = shared.state.lock().unwrap();
            let group = state
                .pools
                .get_mut(id)
                .filter(|p| p.generation == generation)
                .ok_or("CANCELLED")?;
            if opened {
                group.live += 1;
                registered = true;
            }

            let until = if per_connection {
                c.approved_until
            } else {
                group.approved_until
            };
            if until.is_none_or(|t| Instant::now() >= t) {
                if let Some(pending) = group.audit.clone().filter(|_| !per_connection) {
                    while pending.get().is_none() {
                        op.check()?;
                        if state
                            .pools
                            .get(id)
                            .is_none_or(|p| p.generation != generation)
                        {
                            return Err("CANCELLED".into());
                        }
                        state = shared.changed.wait(state).unwrap();
                    }
                    pending.get().unwrap().clone()?;
                } else {
                    let pending = Arc::new(OnceLock::new());
                    if !per_connection {
                        group.audit = Some(pending.clone());
                    }
                    drop(state);
                    let audit = c.conn.authorize();
                    state = shared.state.lock().unwrap();
                    let group = state
                        .pools
                        .get_mut(id)
                        .filter(|p| p.generation == generation)
                        .ok_or("CANCELLED")?;
                    let audit = audit.and_then(|_| {
                        if c.conn.reusable() {
                            Ok(())
                        } else {
                            Err("CANCELLED".into())
                        }
                    });
                    if audit.is_ok() {
                        let until = Some(Instant::now() + APPROVAL_TTL);
                        if per_connection {
                            c.approved_until = until;
                        } else {
                            group.approved_until = until;
                        }
                    }
                    if !per_connection {
                        group.audit = None;
                    }
                    let _ = pending.set(audit.clone());
                    shared.changed.notify_all();
                    audit?;
                }
            }
            if state
                .pools
                .get(id)
                .is_none_or(|p| p.generation != generation)
            {
                return Err("CANCELLED".into());
            }
            drop(state);
            op.check()?;
            run(&mut c.conn)
        })();
        drop(active_watch);
        let result = op.check().and(result);
        let mut state = shared.state.lock().unwrap();
        let Some(p) = state
            .pools
            .get_mut(id)
            .filter(|p| p.generation == generation)
        else {
            return Err("CANCELLED".into());
        };
        p.active.remove(&lease);
        if result.is_ok() && item.as_ref().is_some_and(|c| c.conn.reusable()) {
            p.idle.push(item.take().unwrap());
        }
        if registered && item.is_some() {
            p.live -= 1;
            if p.live == 0 {
                p.approved_until = None;
            }
        }
        p.slots -= 1;
        p.users -= 1;
        if p.users == 0 {
            p.idle_until = Some(Instant::now() + self.idle_ttl);
        }
        shared.changed.notify_all();
        drop(state);
        result
    }
}
impl<C: Physical> Drop for Registry<C> {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
