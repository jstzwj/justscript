//! An opt-in Test262 host. Each worker owns a separate engine and GC heap.
//! Only raw shared storage and messages can cross the thread boundary.
use js_runtime::object::SharedBuffer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

type Broadcast = (Arc<SharedBuffer>, i32);
type Report = Result<String, String>;
type Start = Arc<dyn Fn(String, Agent) -> Result<(), String> + Send + Sync>;

struct Worker {
    inbox: mpsc::Sender<Broadcast>,
    thread: JoinHandle<()>,
}

enum Role {
    Main {
        start: Start,
        reports: mpsc::Receiver<Report>,
        workers: Vec<Worker>,
    },
    Worker(mpsc::Receiver<Broadcast>),
}

pub struct Agent {
    role: Role,
    tx: mpsc::Sender<Report>,
    origin: Instant,
    stopped: Arc<AtomicBool>,
    pub(crate) keep_alive: bool,
}

impl Agent {
    pub fn new(
        keep_alive: bool,
        start: impl Fn(String, Agent) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        let (tx, reports) = mpsc::channel();
        Self {
            role: Role::Main {
                start: Arc::new(start),
                reports,
                workers: Vec::new(),
            },
            tx,
            origin: Instant::now(),
            stopped: Arc::new(AtomicBool::new(false)),
            keep_alive,
        }
    }

    pub(crate) fn start(&mut self, script: String) -> Result<(), String> {
        let Role::Main { start, workers, .. } = &mut self.role else {
            return Err("only the main agent may start workers".into());
        };
        // Reap early to bound stack retention in a long-lived host.
        let mut i = 0;
        while i < workers.len() {
            if workers[i].thread.is_finished() {
                let _ = workers.remove(i).thread.join();
            } else {
                i += 1;
            }
        }
        let (inbox, rx) = mpsc::channel();
        let child = Agent {
            role: Role::Worker(rx),
            tx: self.tx.clone(),
            origin: self.origin,
            stopped: self.stopped.clone(),
            keep_alive: true,
        };
        let run = start.clone();
        let report = self.tx.clone();
        let thread = thread::Builder::new()
            .name("justscript-agent".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(script, child)));
                // The engine and all of its roots have gone away. Run final
                // collection while the thread's GC providers are still alive.
                crate::interp::set_current_object_proto(None);
                crate::builtins::clear_agent_caches();
                js_runtime::gc::heap::collect_worker_heap();
                if let Err(message) = result.unwrap_or_else(|_| Err("worker panicked".into())) {
                    let _ = report.send(Err(message));
                }
            })
            .map_err(|e| e.to_string())?;
        workers.push(Worker { inbox, thread });
        Ok(())
    }

    pub(crate) fn broadcast(&self, bytes: Arc<SharedBuffer>, id: i32) {
        if let Role::Main { workers, .. } = &self.role {
            for worker in workers {
                // A worker that already left is no longer a recipient.
                let _ = worker.inbox.send((bytes.clone(), id));
            }
        }
    }

    pub(crate) fn receive(&self) -> Result<Broadcast, String> {
        let Role::Worker(rx) = &self.role else {
            return Err("receiveBroadcast requires a worker".into());
        };
        rx.recv().map_err(|_| "agent cluster closed".into())
    }

    pub(crate) fn report(&self, text: String) {
        let _ = self.tx.send(Ok(text));
    }

    pub(crate) fn get_report(&self) -> Result<Option<String>, String> {
        match &self.role {
            Role::Main { reports, .. } => reports.try_recv().ok().transpose(),
            Role::Worker(_) => Err("getReport requires the main agent".into()),
        }
    }

    pub(crate) fn now(&self) -> f64 {
        self.origin.elapsed().as_secs_f64() * 1000.0
    }

    pub(crate) fn sleep(&self, delay: Duration) {
        let start = Instant::now();
        while !self.stopped() {
            let remaining = delay.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            thread::park_timeout(remaining);
        }
    }

    pub(crate) fn stop_flag(&self) -> Arc<AtomicBool> {
        self.stopped.clone()
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Role::Main { workers, .. } = &mut self.role {
            self.stopped.store(true, Ordering::Release);
            for worker in workers.drain(..) {
                drop(worker.inbox);
                worker.thread.thread().unpark();
                let _ = worker.thread.join();
            }
        }
    }
}
