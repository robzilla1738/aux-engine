//! Bounded worker pool that fills [`crate::net_loader::NetLoader`]'s cache.
//!
//! Workers share one queue and pull the next job as soon as their fetch ends, so
//! a slow resource never stalls the jobs behind it. A job may be an ES module: its
//! static imports join the queue when its source lands, so a module graph costs
//! about one round trip per level instead of one per file (WHATWG HTML §8.1.4.2,
//! "fetch the descendants of a module script").
//!
//! The pool decides nothing a page can observe. It attempts each URL once, never
//! runs a module, and records no failure: the ordered read that follows picks the
//! result up, checks its type and reports what went wrong at the use site.

use std::collections::{HashSet, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use ae_net::client::HttpClient;
use ae_net::partition::NetworkPartitionKey;
use ae_url::Url;

use crate::net_loader::{
    NetworkPolicy, ReadyBody, SharedSubresourceCache, Slot, fetch_body, module_source, new_client,
    resolve_reference,
};
use crate::page_loader::{ResourceFailure, ResourceFailureReason};
use crate::progressive::extract_static_module_specifiers;

/// Most modules one wave follows. A module past it is fetched when the page asks
/// for it, which starts a wave of its own.
pub(crate) const MAX_WAVE_MODULES: usize = 256;

/// Longest import chain one wave follows.
pub(crate) const MAX_MODULE_DEPTH: usize = 16;

/// One URL to fetch.
pub(crate) struct Job {
    pub(crate) key: String,
    /// Distance from the module the wave started at, or `None` for a resource
    /// whose body names no imports to follow.
    pub(crate) module_depth: Option<usize>,
}

/// What a wave may use and how long it may take.
pub(crate) struct Wave<'a> {
    pub(crate) partition: &'a NetworkPartitionKey,
    pub(crate) policy: NetworkPolicy,
    /// No fetch starts after this instant.
    pub(crate) deadline: Instant,
    /// URLs the page already holds, which a discovered import need not fetch.
    pub(crate) held: HashSet<String>,
    pub(crate) shared: Option<&'a SharedSubresourceCache>,
}

/// One attempted URL.
pub(crate) struct Fetched {
    pub(crate) key: String,
    pub(crate) slot: Slot,
    pub(crate) is_module: bool,
}

struct QueueState {
    waiting: VecDeque<Job>,
    /// Jobs a worker holds. While one runs, more imports may arrive.
    running: usize,
    /// Every URL that is held, queued or attempted.
    seen: HashSet<String>,
    modules: usize,
}

struct Queue {
    state: Mutex<QueueState>,
    changed: Condvar,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the next job, waiting while a running one may still add some.
    fn next(&self, deadline: Instant) -> Option<(Job, Running<'_>)> {
        let mut state = self.lock();
        loop {
            if deadline.saturating_duration_since(Instant::now()).is_zero() {
                return None;
            }
            if let Some(job) = state.waiting.pop_front() {
                state.running += 1;
                return Some((job, Running { queue: self }));
            }
            if state.running == 0 {
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn add_imports(
        &self,
        imports: Vec<String>,
        depth: usize,
        shared: Option<&SharedSubresourceCache>,
    ) {
        let mut state = self.lock();
        for key in imports {
            if state.modules >= MAX_WAVE_MODULES {
                return;
            }
            if shared.is_some_and(|shared| shared.holds(&key)) || !state.seen.insert(key.clone()) {
                continue;
            }
            state.modules += 1;
            state.waiting.push_back(Job {
                key,
                module_depth: Some(depth),
            });
        }
    }

    /// Empties the queue after its transport failed to open.
    fn abandon(&self) -> Vec<Job> {
        self.lock().waiting.drain(..).collect()
    }
}

/// Counts a job as running until it is dropped, also when its worker panics, so
/// the other workers never wait for imports that cannot arrive.
struct Running<'a> {
    queue: &'a Queue,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.queue.lock().running -= 1;
        self.queue.changed.notify_all();
    }
}

/// Fetches `jobs` and the static imports of the modules among them.
///
/// `clients` are the transports earlier waves opened; the wave takes what it needs
/// and leaves every open one behind for the next. Jobs still queued when the
/// deadline passes are left out of the result, and the ordered read records their
/// [`ResourceFailureReason::Deadline`]. A worker that panics loses only its own
/// results, which the ordered read then fetches itself.
pub(crate) fn run_wave(
    jobs: Vec<Job>,
    clients: &mut Vec<HttpClient>,
    mut wave: Wave<'_>,
) -> Vec<Fetched> {
    let modules = jobs.iter().filter(|job| job.module_depth.is_some()).count();
    let workers = if modules == 0 {
        wave.policy.workers().min(jobs.len())
    } else {
        wave.policy.workers()
    };
    let mut seen = std::mem::take(&mut wave.held);
    seen.extend(jobs.iter().map(|job| job.key.clone()));
    let queue = Queue {
        state: Mutex::new(QueueState {
            waiting: jobs.into(),
            running: 0,
            seen,
            modules,
        }),
        changed: Condvar::new(),
    };
    let pool = Mutex::new(std::mem::take(clients));
    let session = ae_base::phase_trace::current_session();
    let mut fetched = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let session = session.clone();
                let (queue, pool, wave) = (&queue, &pool, &wave);
                scope.spawn(move || {
                    if let Some(session) = session {
                        ae_base::phase_trace::install_session(session);
                    }
                    let fetched = run_worker(queue, pool, wave);
                    ae_base::phase_trace::clear_session();
                    fetched
                })
            })
            .collect();
        for handle in handles {
            fetched.extend(handle.join().unwrap_or_default());
        }
    });
    *clients = pool.into_inner().unwrap_or_else(PoisonError::into_inner);
    fetched
}

fn run_worker(queue: &Queue, pool: &Mutex<Vec<HttpClient>>, wave: &Wave<'_>) -> Vec<Fetched> {
    let mut fetched = Vec::new();
    let mut client = None;
    while let Some((job, running)) = queue.next(wave.deadline) {
        let opened = if let Some(open) = client.take() {
            Ok(open)
        } else {
            let pooled = pool.lock().unwrap_or_else(PoisonError::into_inner).pop();
            pooled.map_or_else(|| new_client(wave.policy.resource_timeout), Ok)
        };
        let mut open = match opened {
            Ok(open) => open,
            Err(error) => {
                // Without a transport, keep a typed failure for each remaining job
                // instead of leaving them to a silent second attempt.
                let reason = ResourceFailureReason::Transport(error.to_string());
                fetched.extend(std::iter::once(job).chain(queue.abandon()).map(|job| {
                    let failure = ResourceFailure::new(
                        job.key.clone(),
                        Some(job.key.clone()),
                        reason.clone(),
                    );
                    Fetched {
                        is_module: job.module_depth.is_some(),
                        slot: Slot::Failed(failure),
                        key: job.key,
                    }
                }));
                break;
            }
        };
        let remaining = wave.deadline.saturating_duration_since(Instant::now());
        let budget = wave.policy.resource_timeout.min(remaining);
        let slot = match fetch_body(&mut open, wave.partition, &job.key, &job.key, budget) {
            Ok(body) => {
                if let Some(depth) = job.module_depth
                    && depth < MAX_MODULE_DEPTH
                {
                    queue.add_imports(module_imports(&job.key, &body), depth + 1, wave.shared);
                }
                Slot::from(body)
            }
            Err(failure) => Slot::Failed(failure),
        };
        client = Some(open);
        drop(running);
        fetched.push(Fetched {
            is_module: job.module_depth.is_some(),
            key: job.key,
            slot,
        });
    }
    if let Some(client) = client {
        pool.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(client);
    }
    fetched
}

/// Cache keys of the modules that `body`, fetched as `key`, statically imports.
///
/// They resolve against `key`, the URL by which the script engine knows the
/// module, so they are the URLs it asks for next. A bare specifier needs the
/// document's import map (WHATWG HTML §8.1.6.2) and is left to that request.
pub(crate) fn module_imports(key: &str, body: &ReadyBody) -> Vec<String> {
    let (Some(source), Ok(base)) = (module_source(body), Url::parse(key)) else {
        return Vec::new();
    };
    extract_static_module_specifiers(&source)
        .iter()
        .filter(|specifier| names_a_url(specifier))
        .filter_map(|specifier| resolve_reference(&base, specifier).ok())
        .filter(|import| !import.starts_with("data:"))
        .collect()
}

/// Whether a module specifier is a URL or a relative URL rather than a bare name
/// (WHATWG HTML §8.1.6.3, "resolve a URL-like module specifier").
pub(crate) fn names_a_url(specifier: &str) -> bool {
    ["./", "../", "/", "http://", "https://"]
        .iter()
        .any(|prefix| specifier.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_job_does_not_hold_the_other_workers() {
        let queue = Queue {
            state: Mutex::new(QueueState {
                waiting: VecDeque::from([Job {
                    key: "https://a.test/m.js".to_owned(),
                    module_depth: Some(0),
                }]),
                running: 0,
                seen: HashSet::new(),
                modules: 1,
            }),
            changed: Condvar::new(),
        };
        let deadline = Instant::now() + std::time::Duration::from_mins(1);
        let taken = queue.next(deadline);
        assert!(taken.is_some());
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| queue.next(deadline).is_none());
            // What unwinding does to the job of a worker that panics.
            drop(taken);
            assert!(waiting.join().unwrap_or(false));
        });
    }

    #[test]
    fn a_wave_stops_following_imports_at_its_bound() {
        let queue = Queue {
            state: Mutex::new(QueueState {
                waiting: VecDeque::new(),
                running: 1,
                seen: HashSet::new(),
                modules: 1,
            }),
            changed: Condvar::new(),
        };
        let imports = (0..1_000).map(|index| format!("https://a.test/{index}.js"));
        queue.add_imports(imports.collect(), 1, None);
        assert_eq!(queue.abandon().len(), MAX_WAVE_MODULES - 1);
    }
}
