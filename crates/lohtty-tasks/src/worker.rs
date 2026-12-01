//! A background thread that owns the database, syncs it, and reports its
//! tasks.
//!
//! It re-reads the tasks after each command, every few minutes (urgency
//! changes with time), and soon after another program (`task`) writes the
//! database. With sync set up, it syncs at start, a few seconds after a
//! change (so a burst of changes syncs once), every `sync_interval`, and on
//! [`Command::Sync`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use taskchampion::chrono::{DateTime, Utc};
use taskchampion::{Server, Uuid};

use crate::model::TaskItem;
use crate::parse::Changes;
use crate::store::{DB_FILE, Store, TaskError};
use crate::sync::{SyncSettings, SyncState, load_taskrc, resolve};

/// How often tasks are re-read without a command.
const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);
/// Wait after a change before syncing it.
const SYNC_AFTER_CHANGE: Duration = Duration::from_secs(5);
/// Wait after another program wrote the database before reading it.
const EXTERNAL_SETTLE: Duration = Duration::from_millis(300);
/// The shortest wait before syncing again after a failure.
const MIN_RETRY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Re-read the tasks now.
    Refresh,
    /// Sync now (and settle the sync settings again: a secret may have been
    /// saved since).
    Sync,
    /// Adds a task, and starts it if `start`.
    Add {
        changes: Changes,
        start: bool,
    },
    Modify(Uuid, Changes),
    Start(Uuid),
    Stop(Uuid),
    Done(Uuid),
    Delete(Uuid),
    Undo,
}

impl Command {
    fn changes_tasks(&self) -> bool {
        !matches!(self, Command::Refresh | Command::Sync)
    }
}

/// The tasks as last read.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// Every task, most urgent first.
    pub tasks: Vec<TaskItem>,
    /// Changes not yet sent to a sync server.
    pub unsynced: usize,
    pub taken: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Snapshot(Arc<Snapshot>),
    /// A task was added, with this uuid (sent before the new snapshot).
    Added(Uuid),
    /// A command or a read failed; the last snapshot still stands.
    Failed(TaskError),
    Sync(SyncState),
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerOptions {
    /// The database's folder.
    pub dir: PathBuf,
    /// lohtty's sync settings.
    pub sync: SyncSettings,
    /// When lohtty's settings name no server or folder, use Taskwarrior's
    /// (`taskrc`), if `dir` is Taskwarrior's database.
    pub use_taskrc: bool,
    /// Between two syncs; zero syncs only at start, after changes and on
    /// demand.
    pub sync_interval: Duration,
}

impl WorkerOptions {
    pub fn new(dir: PathBuf) -> WorkerOptions {
        WorkerOptions {
            dir,
            sync: SyncSettings::default(),
            use_taskrc: false,
            sync_interval: Duration::ZERO,
        }
    }
}

enum Message {
    Command(Command),
    /// The database's folder changed (maybe written by another program).
    External,
    Stop,
}

pub struct Worker {
    messages: mpsc::Sender<Message>,
}

impl Worker {
    /// Opens the database on a new thread and sends a first snapshot.
    /// Updates go to the callback, on that thread.
    pub fn spawn(
        options: WorkerOptions,
        on_update: impl FnMut(Update) + Send + 'static,
    ) -> std::io::Result<Worker> {
        let (messages, receiver) = mpsc::channel();
        let external = messages.clone();
        thread::Builder::new()
            .name("lohtty-tasks".to_owned())
            .spawn(move || Runner::new(options, on_update).run(receiver, external))?;
        Ok(Worker { messages })
    }

    pub fn send(&self, command: Command) {
        let _ = self.messages.send(Message::Command(command));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.messages.send(Message::Stop);
    }
}

/// Size and time of the database files: they change when anyone writes.
type Stamp = Vec<Option<(SystemTime, u64)>>;

fn stamp(dir: &Path) -> Stamp {
    [DB_FILE.to_owned(), format!("{DB_FILE}-wal")]
        .iter()
        .map(|name| {
            let meta = std::fs::metadata(dir.join(name)).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        })
        .collect()
}

struct Runner<F> {
    options: WorkerOptions,
    on_update: F,
    store: Option<Store>,
    /// Connected sync server; dropped after a failure, so the settings are
    /// settled again (a secret saved since is used).
    server: Option<Box<dyn Server>>,
    /// Whether any sync is set up (lohtty's settings or Taskwarrior's).
    sync_configured: bool,
    next_refresh: Instant,
    next_sync: Option<Instant>,
    /// Another program may have written: compare stamps at `next_refresh`.
    external: bool,
    /// The database files as left by this thread's last operation.
    stamp: Stamp,
    _watcher: Option<notify::RecommendedWatcher>,
}

impl<F: FnMut(Update)> Runner<F> {
    fn new(options: WorkerOptions, on_update: F) -> Self {
        Runner {
            options,
            on_update,
            store: None,
            server: None,
            sync_configured: false,
            next_refresh: Instant::now() + REFRESH_EVERY,
            next_sync: None,
            external: false,
            stamp: Vec::new(),
            _watcher: None,
        }
    }

    /// Taskwarrior's sync settings, when they apply to this database.
    fn taskrc(&self) -> SyncSettings {
        if !self.options.use_taskrc || !self.options.sync.is_empty() {
            return SyncSettings::default();
        }
        let taskdata = std::env::var_os("TASKDATA").map(PathBuf::from);
        load_taskrc().sync_for(&self.options.dir, taskdata)
    }

    fn run(mut self, messages: mpsc::Receiver<Message>, external: mpsc::Sender<Message>) {
        let taskrc = self.taskrc();
        if taskrc.is_empty()
            && self.options.use_taskrc
            && self.options.sync.is_empty()
            && !load_taskrc().sync.is_empty()
        {
            tracing::info!(
                "Taskwarrior's sync settings not used: {} isn't Taskwarrior's database",
                self.options.dir.display()
            );
        }
        self.sync_configured = !self.options.sync.is_empty() || !taskrc.is_empty();
        if self.sync_configured {
            self.next_sync = Some(Instant::now());
        } else {
            (self.on_update)(Update::Sync(SyncState::Off));
        }
        let mut command = Some(Command::Refresh);
        loop {
            if let Some(c) = command.take() {
                self.handle(c, &external);
            }
            let now = Instant::now();
            if self.next_sync.is_some_and(|at| now >= at) {
                self.sync();
            }
            if now >= self.next_refresh {
                self.timed_refresh();
            }
            let wake = self
                .next_sync
                .map_or(self.next_refresh, |s| s.min(self.next_refresh));
            command = match messages.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(Message::Command(c)) => Some(c),
                Ok(Message::External) => {
                    self.external = true;
                    self.next_refresh = self.next_refresh.min(Instant::now() + EXTERNAL_SETTLE);
                    None
                }
                Err(RecvTimeoutError::Timeout) => None,
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            };
        }
    }

    /// The store, opened on first use (and retried after a failure).
    fn open(&mut self, external: &mpsc::Sender<Message>) -> bool {
        if self.store.is_some() {
            return true;
        }
        match Store::open(&self.options.dir) {
            Ok(s) => {
                self.store = Some(s);
                self._watcher = watch(&self.options.dir, external.clone());
                true
            }
            Err(e) => {
                tracing::warn!("can't open tasks in {}: {e}", self.options.dir.display());
                (self.on_update)(Update::Failed(e));
                false
            }
        }
    }

    fn handle(&mut self, command: Command, external: &mpsc::Sender<Message>) {
        if !self.open(external) {
            return;
        }
        if command == Command::Sync {
            self.server = None;
            self.sync_configured = true;
            self.sync();
            return;
        }
        let changes = command.changes_tasks();
        let Some(store) = self.store.as_mut() else {
            return;
        };
        match execute(store, command) {
            Ok(added) => {
                if let Some(uuid) = added {
                    (self.on_update)(Update::Added(uuid));
                }
                if changes {
                    self.sync_soon();
                }
            }
            Err(e) => (self.on_update)(Update::Failed(e)),
        }
        self.send_snapshot();
    }

    fn sync_soon(&mut self) {
        if self.sync_configured {
            let at = Instant::now() + SYNC_AFTER_CHANGE;
            self.next_sync = Some(self.next_sync.map_or(at, |s| s.min(at)));
        }
    }

    fn timed_refresh(&mut self) {
        self.next_refresh = Instant::now() + REFRESH_EVERY;
        let external = std::mem::take(&mut self.external);
        if external && stamp(&self.options.dir) == self.stamp {
            // Only this thread's own writes (or reads) touched the folder.
            return;
        }
        if external {
            tracing::debug!("tasks changed by another program");
            self.sync_soon();
        }
        self.send_snapshot();
    }

    fn send_snapshot(&mut self) {
        let Some(store) = self.store.as_mut() else {
            return;
        };
        let snap = snapshot(store);
        self.stamp = stamp(&self.options.dir);
        match snap {
            Ok(snap) => (self.on_update)(Update::Snapshot(Arc::new(snap))),
            Err(e) => (self.on_update)(Update::Failed(e)),
        }
    }

    fn sync(&mut self) {
        let interval = self.options.sync_interval;
        let next = |failed: bool| {
            let wait = if failed {
                interval.max(MIN_RETRY)
            } else {
                interval
            };
            (!wait.is_zero()).then(|| Instant::now() + wait)
        };
        self.next_sync = None;
        if self.store.is_none() {
            return;
        }
        if self.server.is_none() {
            match resolve(&self.options.sync, &self.taskrc()) {
                Ok(None) => {
                    self.sync_configured = false;
                    (self.on_update)(Update::Sync(SyncState::Off));
                    return;
                }
                Ok(Some(target)) => {
                    tracing::info!("tasks sync with {target:?}");
                    let store = self.store.as_mut().expect("opened above");
                    match store.connect(&target) {
                        Ok(server) => self.server = Some(server),
                        Err(e) => return self.sync_failed(e.to_string(), next(true)),
                    }
                }
                Err(e) => return self.sync_failed(e, next(true)),
            }
        }
        (self.on_update)(Update::Sync(SyncState::Syncing));
        let (Some(store), Some(server)) = (self.store.as_mut(), self.server.as_mut()) else {
            return;
        };
        match store.sync(server) {
            Ok(()) => {
                (self.on_update)(Update::Sync(SyncState::Synced(Utc::now())));
                self.next_sync = next(false);
                self.send_snapshot();
            }
            Err(e) => {
                self.server = None;
                self.sync_failed(e.to_string(), next(true));
            }
        }
    }

    fn sync_failed(&mut self, error: String, next: Option<Instant>) {
        tracing::warn!("tasks sync failed: {error}");
        self.next_sync = next;
        (self.on_update)(Update::Sync(SyncState::Failed {
            error,
            at: Utc::now(),
        }));
    }
}

/// Watches the database's folder; `None` if the platform can't.
fn watch(dir: &Path, tx: mpsc::Sender<Message>) -> Option<notify::RecommendedWatcher> {
    use notify::Watcher;
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let ours = event.is_ok_and(|e| {
            e.paths.iter().any(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(DB_FILE))
            })
        });
        if ours {
            let _ = tx.send(Message::External);
        }
    })
    .inspect_err(|e| tracing::warn!("can't watch the tasks folder: {e}"))
    .ok()?;
    // FSEvents (macOS) reports real paths: through a symlink (`/var` is one
    // to `/private/var`) nothing would match.
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
    watcher
        .watch(&dir, notify::RecursiveMode::NonRecursive)
        .inspect_err(|e| tracing::warn!("can't watch the tasks folder: {e}"))
        .ok()?;
    Some(watcher)
}

/// Runs a command; the uuid of the task it added, if any.
fn execute(store: &mut Store, command: Command) -> Result<Option<Uuid>, TaskError> {
    match command {
        Command::Refresh | Command::Sync => {}
        Command::Add { changes, start } => {
            let uuid = store.add(&changes)?;
            if start {
                store.start(uuid)?;
            }
            return Ok(Some(uuid));
        }
        Command::Modify(uuid, changes) => store.modify(uuid, &changes)?,
        Command::Start(uuid) => store.start(uuid)?,
        Command::Stop(uuid) => store.stop(uuid)?,
        Command::Done(uuid) => store.done(uuid)?,
        Command::Delete(uuid) => store.delete(uuid)?,
        Command::Undo => {
            store.undo()?;
        }
    }
    Ok(None)
}

fn snapshot(store: &mut Store) -> Result<Snapshot, TaskError> {
    Ok(Snapshot {
        tasks: store.tasks()?,
        unsynced: store.unsynced()?,
        taken: Utc::now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_changes;
    use taskchampion::chrono::Local;

    fn spawn(options: WorkerOptions) -> (Worker, impl Fn() -> Update) {
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(options, move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        (worker, move || {
            rx.recv_timeout(Duration::from_secs(10)).unwrap()
        })
    }

    fn add(worker: &Worker, line: &str, start: bool) {
        worker.send(Command::Add {
            changes: parse_changes(line, &Local::now()).unwrap(),
            start,
        });
    }

    #[test]
    fn commands_produce_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let (worker, next) = spawn(WorkerOptions::new(dir.path().to_owned()));
        assert_eq!(next(), Update::Sync(SyncState::Off));
        let Update::Snapshot(first) = next() else {
            panic!("expected the first snapshot");
        };
        assert!(first.tasks.is_empty());

        add(&worker, "hello +x", true);
        let Update::Added(uuid) = next() else {
            panic!("expected Added");
        };
        let Update::Snapshot(snap) = next() else {
            panic!("expected a snapshot");
        };
        assert_eq!(snap.tasks.len(), 1);
        assert_eq!(snap.tasks[0].uuid, uuid);
        assert!(snap.tasks[0].is_active());

        worker.send(Command::Done(Uuid::new_v4()));
        assert!(matches!(next(), Update::Failed(TaskError::NotFound(_))));
        assert!(matches!(next(), Update::Snapshot(_)));
    }

    #[test]
    fn syncs_at_start_and_on_demand() {
        let (dir, server) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let options = WorkerOptions {
            sync: SyncSettings {
                folder: Some(server.path().to_owned()),
                ..SyncSettings::default()
            },
            ..WorkerOptions::new(dir.path().to_owned())
        };
        let (worker, next) = spawn(options);
        // The first snapshot, then the sync at start.
        assert!(matches!(next(), Update::Snapshot(_)));
        assert_eq!(next(), Update::Sync(SyncState::Syncing));
        assert!(matches!(next(), Update::Sync(SyncState::Synced(_))));
        assert!(matches!(next(), Update::Snapshot(_)));

        add(&worker, "to sync", false);
        assert!(matches!(next(), Update::Added(_)));
        let Update::Snapshot(snap) = next() else {
            panic!("expected a snapshot");
        };
        assert!(snap.unsynced > 0);
        worker.send(Command::Sync);
        assert_eq!(next(), Update::Sync(SyncState::Syncing));
        assert!(matches!(next(), Update::Sync(SyncState::Synced(_))));
        let Update::Snapshot(snap) = next() else {
            panic!("expected a snapshot");
        };
        assert_eq!(snap.unsynced, 0);
    }

    #[test]
    fn bad_settings_fail_without_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let options = WorkerOptions {
            sync: SyncSettings {
                server: Some("https://tw.invalid".to_owned()),
                client_id: Some("not-a-uuid".to_owned()),
                ..SyncSettings::default()
            },
            ..WorkerOptions::new(dir.path().to_owned())
        };
        let (worker, next) = spawn(options);
        assert!(matches!(next(), Update::Snapshot(_)));
        let Update::Sync(SyncState::Failed { error, .. }) = next() else {
            panic!("expected a failed sync");
        };
        assert!(error.contains("UUID"));
        add(&worker, "still works", false);
        assert!(matches!(next(), Update::Added(_)));
    }

    #[test]
    fn notices_another_program_writing() {
        let dir = tempfile::tempdir().unwrap();
        let (_worker, next) = spawn(WorkerOptions::new(dir.path().to_owned()));
        assert_eq!(next(), Update::Sync(SyncState::Off));
        assert!(matches!(next(), Update::Snapshot(_)));
        // FSEvents (macOS) takes a moment to start reporting.
        thread::sleep(Duration::from_secs(1));
        // Another program writing changes the file's time. (A second
        // SQLite connection in this process would do, except that macOS
        // reports no event for it; `task` in its own process works.)
        let db = std::fs::File::options()
            .write(true)
            .open(dir.path().join(DB_FILE))
            .unwrap();
        db.set_modified(SystemTime::now() + Duration::from_secs(2))
            .unwrap();
        assert!(matches!(next(), Update::Snapshot(_)));
    }

    #[test]
    fn ignores_its_own_writes() {
        let dir = tempfile::tempdir().unwrap();
        let (worker, next) = spawn(WorkerOptions::new(dir.path().to_owned()));
        assert_eq!(next(), Update::Sync(SyncState::Off));
        assert!(matches!(next(), Update::Snapshot(_)));
        thread::sleep(Duration::from_secs(1));
        add(&worker, "mine", false);
        assert!(matches!(next(), Update::Added(_)));
        assert!(matches!(next(), Update::Snapshot(_)));
        // The events of that write don't cause another read.
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(next());
        });
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());
    }
}
