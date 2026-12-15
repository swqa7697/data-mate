//! Exercise the standalone Rust registry before a database or service can mask lifecycle errors.
use super::{Operation, Physical, Registry};
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

struct Session {
    live: Arc<AtomicBool>,
    audits: Arc<AtomicUsize>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}
impl Physical for Session {
    fn reusable(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }
    fn authorize(&mut self) -> Result<(), String> {
        self.audits.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
        let live = self.live.clone();
        Arc::new(move || live.store(false, Ordering::Release))
    }
}
#[test]
fn shared_approval_ends_after_the_last_physical_disconnect() {
    let registry = Registry::new(std::time::Duration::from_secs(300)).unwrap();
    let audits = Arc::new(AtomicUsize::default());
    let create = || {
        Ok(Session {
            live: Arc::new(AtomicBool::new(true)),
            audits: audits.clone(),
        })
    };
    let open = |per_connection, run: &dyn Fn(&mut Session) -> Result<(), String>| {
        registry.with_connection(
            &Operation::default(),
            "profile",
            [1; 32],
            per_connection,
            create,
            run,
        )
    };
    let (report, opened) = mpsc::channel();
    let hold = Barrier::new(3);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                open(false, &|s| {
                    report.send(s.live.clone()).unwrap();
                    hold.wait();
                    Ok(())
                })
                .unwrap()
            });
        }
        hold.wait();
    });
    let first = opened.recv().unwrap();
    let second = opened.recv().unwrap();
    assert_eq!(audits.load(Ordering::Relaxed), 1);
    first.store(false, Ordering::Release);
    open(false, &|_| Ok(())).unwrap();
    assert_eq!(audits.load(Ordering::Relaxed), 1);
    second.store(false, Ordering::Release);
    open(false, &|_| Ok(())).unwrap();
    assert_eq!(audits.load(Ordering::Relaxed), 2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                open(true, &|_| {
                    hold.wait();
                    Ok(())
                })
                .unwrap()
            });
        }
        hold.wait();
    });
    assert_eq!(audits.load(Ordering::Relaxed), 4);
    let (started, wait) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            open(true, &|s| {
                started.send(()).unwrap();
                while s.reusable() {
                    std::thread::park_timeout(std::time::Duration::from_millis(1));
                }
                Ok(())
            })
        });
        wait.recv().unwrap();
        registry.invalidate("profile");
        assert_eq!(worker.join().unwrap().unwrap_err(), "CANCELLED");
    });
    registry.close();
    assert!(matches!(registry.isolated(), Err(e) if e=="SERVICE_UNAVAILABLE"));
    assert_eq!(open(false, &|_| Ok(())).unwrap_err(), "SERVICE_UNAVAILABLE");
}

#[test]
fn full_admission_queue_releases_cancelled_waiters() {
    let gate = Arc::new(super::Admission::default());
    let active = (0..32).map(|_| gate.request().unwrap()).collect::<Vec<_>>();
    let waiting = (0..128)
        .map(|_| gate.request().unwrap())
        .collect::<Vec<_>>();
    assert!(gate.request().is_none());
    let op = Operation::default();
    std::thread::scope(|scope| {
        let threads = waiting
            .into_iter()
            .map(|mut ticket| {
                let op = op.clone();
                scope.spawn(move || ticket.acquire(&op))
            })
            .collect::<Vec<_>>();
        op.cancel();
        for t in threads {
            assert_eq!(t.join().unwrap(), Err("CANCELLED".to_owned()));
        }
    });
    drop(active);
    assert_eq!(gate.usage(), (0, 0));
}

#[test]
fn leases_bound_pool_size_and_recheck_expired_approval() {
    use std::time::{Duration, Instant};
    struct Audited(Arc<AtomicBool>, Arc<AtomicBool>);
    impl Drop for Audited {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    impl Physical for Audited {
        fn reusable(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
        fn authorize(&mut self) -> Result<(), String> {
            if self.1.load(Ordering::Acquire) {
                Err("READ_ONLY_VIOLATION".into())
            } else {
                Ok(())
            }
        }
        fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
            let live = self.0.clone();
            Arc::new(move || live.store(false, Ordering::Release))
        }
    }
    let registry = Registry::new(Duration::from_secs(300)).unwrap();
    let denied = Arc::new(AtomicBool::new(false));
    let create = || Ok(Audited(Arc::new(AtomicBool::new(true)), denied.clone()));
    let open = |id: &str, key, individual, run: &dyn Fn(&mut Audited) -> Result<(), String>| {
        registry.with_connection(&Operation::default(), id, key, individual, create, run)
    };
    let noop = |_: &mut Audited| Ok(());
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let release = Arc::new(Barrier::new(9));
        let mut jobs = Vec::new();
        for _ in 0..8 {
            let release = release.clone();
            let tx = tx.clone();
            let open = &open;
            jobs.push(scope.spawn(move || {
                open("profile", [1; 32], false, &|_| {
                    tx.send(()).unwrap();
                    release.wait();
                    Ok(())
                })
            }));
        }
        for _ in 0..8 {
            rx.recv().unwrap();
        }
        let next = scope.spawn(|| open("profile", [1; 32], false, &noop));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = registry.shared.state.lock().unwrap();
            let p = &state.pools["profile"];
            if p.users == 9 {
                assert_eq!(p.slots, 8);
                break;
            }
            drop(state);
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        release.wait();
        for t in jobs {
            t.join().unwrap().unwrap();
        }
        next.join().unwrap().unwrap();
    });
    assert_eq!(
        registry.shared.state.lock().unwrap().pools["profile"]
            .idle
            .len(),
        8
    );
    let (tx, rx) = mpsc::channel();
    open("profile", [1; 32], false, &|c| {
        tx.send(c.0.clone()).unwrap();
        Ok(())
    })
    .unwrap();
    let old = rx.recv().unwrap();
    open("profile", [2; 32], false, &noop).unwrap();
    assert!(!old.load(Ordering::Acquire));
    denied.store(true, Ordering::Release);
    open("profile", [2; 32], false, &noop).unwrap();
    // Move the audit deadline into the past while keeping the same physical socket.
    registry
        .shared
        .state
        .lock()
        .unwrap()
        .pools
        .get_mut("profile")
        .unwrap()
        .approved_until = Some(Instant::now());
    assert_eq!(
        open("profile", [2; 32], false, &noop),
        Err("READ_ONLY_VIOLATION".into())
    );
    denied.store(false, Ordering::Release);
    open("profile", [2; 32], false, &noop).unwrap();
    // Fresh MongoDB and Redis sockets require their own live approval.
    // Expire one idle socket while its sibling remains approved.
    registry.invalidate("profile");
    let (entered, opened) = mpsc::channel();
    let (resume, hold) = mpsc::channel();
    std::thread::scope(|scope| {
        let first = scope.spawn(move || {
            open("profile", [2; 32], true, &|c| {
                entered.send(c.0.clone()).unwrap();
                hold.recv().unwrap();
                Ok(())
            })
        });
        let original = opened.recv().unwrap();
        denied.store(true, Ordering::Release);
        assert_eq!(
            open("profile", [2; 32], true, &noop),
            Err("READ_ONLY_VIOLATION".into())
        );
        denied.store(false, Ordering::Release);
        open("profile", [2; 32], true, &|c| {
            tx.send(c.0.clone()).unwrap();
            Ok(())
        })
        .unwrap();
        let second = rx.recv().unwrap();
        resume.send(()).unwrap();
        first.join().unwrap().unwrap();
        {
            let mut state = registry.shared.state.lock().unwrap();
            let group = state.pools.get_mut("profile").unwrap();
            let item = group
                .idle
                .iter_mut()
                .find(|c| Arc::ptr_eq(&c.conn.0, &original))
                .unwrap();
            item.approved_until = Some(Instant::now());
        }
        denied.store(true, Ordering::Release);
        assert_eq!(
            open("profile", [2; 32], true, &noop),
            Err("READ_ONLY_VIOLATION".into())
        );
        open("profile", [2; 32], true, &|c| {
            assert!(Arc::ptr_eq(&c.0, &second));
            Ok(())
        })
        .unwrap();
        denied.store(false, Ordering::Release);
    });
    for i in 0..17 {
        open(&format!("profile-{i}"), [1; 32], false, &noop).unwrap();
    }
    assert_eq!(registry.shared.state.lock().unwrap().pools.len(), 16);
    let short = Registry::new(Duration::from_millis(10)).unwrap();
    short
        .with_connection(
            &Operation::default(),
            "short",
            [1; 32],
            false,
            create,
            |c| {
                tx.send(c.0.clone()).unwrap();
                Ok(())
            },
        )
        .unwrap();
    let live = rx.recv().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while live.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}
