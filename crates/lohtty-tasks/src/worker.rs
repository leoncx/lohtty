//! A background thread that owns the database and reports its tasks.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use taskchampion::Uuid;
use taskchampion::chrono::{DateTime, Utc};

use crate::model::TaskItem;
use crate::parse::Changes;
use crate::store::{Store, TaskError};

/// How often tasks are re-read without a command, so urgency and changes
/// made by another program (`task`, a sync) show up.
const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Re-read the tasks now.
    Refresh,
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
}

enum Message {
    Command(Command),
    Stop,
}

pub struct Worker {
    messages: mpsc::Sender<Message>,
}

impl Worker {
    /// Opens the database in `dir` on a new thread and sends a first
    /// snapshot. Updates go to the callback, on that thread.
    pub fn spawn(
        dir: PathBuf,
        on_update: impl FnMut(Update) + Send + 'static,
    ) -> std::io::Result<Worker> {
        let (messages, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("lohtty-tasks".to_owned())
            .spawn(move || run(dir, receiver, on_update))?;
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

fn run(dir: PathBuf, messages: mpsc::Receiver<Message>, mut on_update: impl FnMut(Update)) {
    let mut store: Option<Store> = None;
    let mut command = Some(Command::Refresh);
    loop {
        if let Some(c) = command.take() {
            // Opened lazily, so a database that couldn't be opened (locked,
            // unreadable) is tried again on the next command.
            if store.is_none() {
                match Store::open(&dir) {
                    Ok(s) => store = Some(s),
                    Err(e) => {
                        tracing::warn!("can't open tasks in {}: {e}", dir.display());
                        on_update(Update::Failed(e));
                    }
                }
            }
            if let Some(s) = store.as_mut() {
                match execute(s, c) {
                    Ok(Some(uuid)) => on_update(Update::Added(uuid)),
                    Ok(None) => {}
                    Err(e) => on_update(Update::Failed(e)),
                }
                match snapshot(s) {
                    Ok(snap) => on_update(Update::Snapshot(Arc::new(snap))),
                    Err(e) => on_update(Update::Failed(e)),
                }
            }
        }
        command = match messages.recv_timeout(REFRESH_EVERY) {
            Ok(Message::Command(c)) => Some(c),
            Err(RecvTimeoutError::Timeout) => Some(Command::Refresh),
            Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
        };
    }
}

/// Runs a command; the uuid of the task it added, if any.
fn execute(store: &mut Store, command: Command) -> Result<Option<Uuid>, TaskError> {
    match command {
        Command::Refresh => {}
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

    #[test]
    fn commands_produce_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(dir.path().to_owned(), move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();

        let Update::Snapshot(first) = next() else {
            panic!("expected the first snapshot");
        };
        assert!(first.tasks.is_empty());

        let changes = parse_changes("hello +x", &Local::now()).unwrap();
        worker.send(Command::Add {
            changes,
            start: true,
        });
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
}
