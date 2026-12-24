//! Carries `IndexedDB` batches to the database server off the page's thread, so
//! a commit that waits for the disk never holds a frame.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ae_kernel::storage_proc::{StorageProcessClient, StorageScopeHeader};
use ae_storage::idb::{Command, ErrorKind, Event};
use ae_storage::{StorageBucketKey, idb_wire};

/// How often a page with nothing outstanding asks for other pages' effects.
const POLL_INTERVAL: Duration = Duration::from_millis(8);

/// The blocking channel to a database server: the embedder's to its storage
/// process, or a renderer's to the browser process.
pub(crate) trait DatabaseLink: Send + 'static {
    /// Carries one encoded command batch and returns the encoded event batches
    /// waiting for the page. `None` if the outcome is unknown.
    fn exchange(
        &mut self,
        key: &StorageBucketKey,
        page: u64,
        commands: Vec<u8>,
    ) -> Option<Vec<Vec<u8>>>;

    /// How often the server has been restarted, which forgets every page.
    fn generation(&self) -> u64;
}

impl DatabaseLink for StorageProcessClient {
    fn exchange(
        &mut self,
        key: &StorageBucketKey,
        page: u64,
        commands: Vec<u8>,
    ) -> Option<Vec<Vec<u8>>> {
        let scope = StorageScopeHeader::from_parts(
            key.partition.raw(),
            &key.top_level_site,
            &key.origin,
            &key.bucket,
        )
        .ok()?;
        self.idb_exchange(&scope, page, commands).ok()
    }

    fn generation(&self) -> u64 {
        self.restart_count()
    }
}

struct Job {
    key: StorageBucketKey,
    page: u64,
    commands: Vec<Command>,
}

struct Reply {
    page: u64,
    events: Vec<Event>,
    /// Answered a batch of commands rather than a poll.
    batch: bool,
    /// How often the server had been restarted.
    generation: u64,
}

/// What one page is owed.
#[derive(Debug, Default)]
struct Page {
    events: Vec<Event>,
    batches: usize,
    polling: bool,
    polled: Option<Instant>,
    /// The process generation that knows this page.
    generation: Option<u64>,
    /// The page sent `Disconnect`; nothing more is owed to it.
    gone: bool,
}

#[derive(Debug)]
struct Worker {
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    thread: JoinHandle<()>,
}

/// The I/O thread of one database link, started on first use.
#[derive(Debug, Default)]
pub(crate) struct DatabaseThread {
    worker: Option<Worker>,
    pages: BTreeMap<u64, Page>,
}

impl DatabaseThread {
    fn worker<L: DatabaseLink>(&mut self, link: &Arc<Mutex<L>>) -> Option<&Worker> {
        if self.worker.is_none() {
            let (jobs, incoming) = mpsc::channel::<Job>();
            let (outgoing, replies) = mpsc::channel::<Reply>();
            let link = Arc::clone(link);
            let thread = std::thread::Builder::new()
                .name("ae-idb-io".to_owned())
                .spawn(move || serve(&link, &incoming, &outgoing))
                .ok()?;
            self.worker = Some(Worker {
                jobs,
                replies,
                thread,
            });
        }
        self.worker.as_ref()
    }

    /// Queues a batch; an empty one is a poll. A batch that cannot be queued
    /// is reported as failed, never dropped.
    pub(crate) fn send<L: DatabaseLink>(
        &mut self,
        link: &Arc<Mutex<L>>,
        key: &StorageBucketKey,
        page: u64,
        commands: Vec<Command>,
    ) {
        let batch = !commands.is_empty();
        let gone = commands.contains(&Command::Disconnect);
        let job = Job {
            key: key.clone(),
            page,
            commands,
        };
        let sent = self.worker(link).map(|worker| worker.jobs.send(job));
        let state = self.pages.entry(page).or_default();
        state.gone |= gone;
        match sent {
            Some(Ok(())) if batch => state.batches += 1,
            Some(Ok(())) => {
                state.polling = true;
                state.polled = Some(Instant::now());
            }
            Some(Err(mpsc::SendError(job))) => state.events.extend(failures(&job.commands)),
            None => {}
        }
    }

    fn accept(&mut self, reply: Reply) {
        let state = self.pages.entry(reply.page).or_default();
        if reply.batch {
            state.batches = state.batches.saturating_sub(1);
        } else {
            state.polling = false;
        }
        if state.gone && state.batches == 0 {
            self.pages.remove(&reply.page);
            return;
        }
        // A restarted process has forgotten the page: tell it once, ahead of
        // whatever the new process answered.
        if state
            .generation
            .is_some_and(|known| known != reply.generation)
        {
            state.events.push(Event::Lost);
        }
        state.generation = Some(reply.generation);
        state.events.extend(reply.events);
    }

    pub(crate) fn receive<L: DatabaseLink>(
        &mut self,
        link: &Arc<Mutex<L>>,
        key: &StorageBucketKey,
        page: u64,
        wait: Duration,
    ) -> Vec<Event> {
        while let Some(reply) = self.worker.as_ref().and_then(|w| w.replies.try_recv().ok()) {
            self.accept(reply);
        }
        let deadline = Instant::now() + wait;
        while self
            .pages
            .get(&page)
            .is_some_and(|state| state.events.is_empty() && state.batches > 0)
        {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(Ok(reply)) = self
                .worker
                .as_ref()
                .filter(|_| !left.is_zero())
                .map(|w| w.replies.recv_timeout(left))
            else {
                break;
            };
            self.accept(reply);
        }
        let state = self.pages.entry(page).or_default();
        let events = std::mem::take(&mut state.events);
        let quiet = state.batches == 0 && !state.polling;
        let due = state
            .polled
            .is_none_or(|last| last.elapsed() >= POLL_INTERVAL);
        if events.is_empty() && quiet && due {
            self.send(link, key, page, Vec::new());
        }
        events
    }

    pub(crate) fn awaiting(&self, page: u64) -> bool {
        self.pages
            .get(&page)
            .is_some_and(|state| state.batches > 0 || !state.events.is_empty())
    }
}

impl Drop for DatabaseThread {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.jobs);
            // What is queued is written before the storage process goes away.
            let _ = worker.thread.join();
        }
    }
}

fn serve<L: DatabaseLink>(link: &Mutex<L>, jobs: &Receiver<Job>, replies: &Sender<Reply>) {
    for job in jobs {
        let events = exchange(link, &job).unwrap_or_else(|| failures(&job.commands));
        let reply = Reply {
            page: job.page,
            generation: link.lock().map_or(0, |link| link.generation()),
            events,
            batch: !job.commands.is_empty(),
        };
        // The receiver goes away first when the partition is dropped; queued
        // writes are still carried out.
        let _ = replies.send(reply);
    }
}

fn exchange<L: DatabaseLink>(link: &Mutex<L>, job: &Job) -> Option<Vec<Event>> {
    let commands = if job.commands.is_empty() {
        Vec::new()
    } else {
        idb_wire::encode_commands(&job.commands)
    };
    let batches = link.lock().ok()?.exchange(&job.key, job.page, commands)?;
    let mut events = Vec::new();
    for batch in batches {
        events.extend(idb_wire::decode_events(&batch).ok()?);
    }
    Some(events)
}

/// What the page hears when the outcome of a batch is unknown: every request
/// and transaction in it failed. Nothing is reported as stored.
fn failures(commands: &[Command]) -> Vec<Event> {
    let error = ErrorKind::Unknown;
    let mut events = Vec::new();
    for command in commands {
        let event = match command {
            Command::Open { request, .. }
            | Command::DeleteDatabase { request, .. }
            | Command::ListDatabases { request } => Event::Failed {
                request: *request,
                error,
            },
            Command::Begin { txn, .. } | Command::Request { txn, .. } | Command::Commit { txn } => {
                Event::Aborted {
                    txn: *txn,
                    error: Some(error),
                }
            }
            Command::VersionChangeHandled { .. }
            | Command::Close { .. }
            | Command::Abort { .. }
            | Command::Disconnect => continue,
        };
        if !events.contains(&event) {
            events.push(event);
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use ae_base::StoragePartitionId;

    struct FakeLink {
        replies: Option<Vec<Vec<u8>>>,
        generation: u64,
    }

    impl DatabaseLink for FakeLink {
        fn exchange(
            &mut self,
            _key: &StorageBucketKey,
            _page: u64,
            _commands: Vec<u8>,
        ) -> Option<Vec<Vec<u8>>> {
            self.replies.clone()
        }

        fn generation(&self) -> u64 {
            self.generation
        }
    }

    fn key() -> StorageBucketKey {
        StorageBucketKey {
            partition: StoragePartitionId::new(1),
            top_level_site: "https://example.test".to_owned(),
            origin: "https://example.test".to_owned(),
            bucket: "default".to_owned(),
        }
    }

    fn empty_batch() -> Vec<Vec<u8>> {
        vec![idb_wire::encode_events(&[])]
    }

    #[test]
    fn a_restarted_storage_process_is_reported_once() {
        let link = Arc::new(Mutex::new(FakeLink {
            replies: Some(empty_batch()),
            generation: 0,
        }));
        let mut thread = DatabaseThread::default();
        let key = key();
        let list = |request| Command::ListDatabases { request };
        thread.send(&link, &key, 1, vec![list(1)]);
        let _ = thread.receive(&link, &key, 1, Duration::from_millis(200));
        link.lock().unwrap().generation = 1;
        thread.send(&link, &key, 1, vec![list(2)]);
        let events = thread.receive(&link, &key, 1, Duration::from_millis(200));
        assert!(events.contains(&Event::Lost), "{events:?}");
    }

    #[test]
    fn a_failed_exchange_reports_each_request_as_failed() {
        let link = Arc::new(Mutex::new(FakeLink {
            replies: None,
            generation: 0,
        }));
        let mut thread = DatabaseThread::default();
        let key = key();
        thread.send(
            &link,
            &key,
            7,
            vec![Command::Begin {
                txn: 3,
                connection: 1,
                scope: vec![vec![b's' as u16]],
                mode: ae_storage::idb::Mode::ReadWrite,
                durability: ae_storage::idb::Durability::Default,
            }],
        );
        let events = thread.receive(&link, &key, 7, Duration::from_millis(200));
        assert!(
            events.contains(&Event::Aborted {
                txn: 3,
                error: Some(ErrorKind::Unknown)
            }),
            "{events:?}"
        );
    }
}
