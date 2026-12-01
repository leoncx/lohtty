//! The task database: TaskChampion's SQLite replica, behind a blocking API.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use taskchampion::chrono::{DateTime, Utc};
use taskchampion::storage::AccessMode;
use taskchampion::{Operation, Operations, Replica, Server, SqliteStorage, Tag, Task, Uuid};
use tokio::runtime::Runtime;

use crate::model::{Annotation, Priority, Status, TaskItem};
use crate::parse::{Changes, ParseError};
use crate::sync::SyncTarget;
use crate::urgency;

/// The database file TaskChampion keeps in its data directory.
pub const DB_FILE: &str = "taskchampion.sqlite3";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum TaskError {
    #[error("task database: {0}")]
    Database(String),
    #[error("no task {0}")]
    NotFound(Uuid),
    #[error("a task needs a description")]
    NoDescription,
    #[error("invalid tag {0:?}")]
    InvalidTag(String),
    #[error(transparent)]
    Parse(#[from] ParseError),
}

impl From<taskchampion::Error> for TaskError {
    fn from(e: taskchampion::Error) -> TaskError {
        TaskError::Database(format!("{e:#}"))
    }
}

impl From<std::io::Error> for TaskError {
    fn from(e: std::io::Error) -> TaskError {
        TaskError::Database(e.to_string())
    }
}

type Result<T, E = TaskError> = std::result::Result<T, E>;

/// Where tasks live when the config doesn't say:
/// 1. `$TASKDATA`, as Taskwarrior;
/// 2. Taskwarrior 3's database, if there is one (`data.location` in its
///    `taskrc`, else `~/.task`; then `<data dir>/task`), so both see the
///    same tasks;
/// 3. lohtty's own data directory.
///
/// Taskwarrior 2's files (`pending.data`) aren't read: `task import` them
/// into Taskwarrior 3 first.
pub fn default_data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("TASKDATA") {
        return Some(dir.into());
    }
    let candidates = [
        crate::sync::load_taskrc().data_dir(None),
        dirs::data_dir().map(|d| d.join("task")),
    ];
    if let Some(dir) = candidates
        .into_iter()
        .flatten()
        .find(|d| d.join(DB_FILE).is_file())
    {
        return Some(dir);
    }
    dirs::data_dir().map(|d| d.join("lohtty").join("tasks"))
}

pub struct Store {
    runtime: Runtime,
    replica: Replica<SqliteStorage>,
}

impl Store {
    /// Opens the database in `dir`, creating both if needed.
    pub fn open(dir: &Path) -> Result<Store> {
        std::fs::create_dir_all(dir)?;
        // I/O and timers: sync talks HTTP.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let storage = runtime.block_on(SqliteStorage::new(dir, AccessMode::ReadWrite, true))?;
        let mut replica = Replica::new(storage);
        // Short ids for pending tasks only, from 1, as Taskwarrior numbers them.
        runtime.block_on(replica.rebuild_working_set(true))?;
        Ok(Store { runtime, replica })
    }

    /// Every task, with urgency, most urgent first.
    pub fn tasks(&mut self) -> Result<Vec<TaskItem>> {
        let now = Utc::now();
        let working_set = self.runtime.block_on(self.replica.working_set())?;
        let all = self.runtime.block_on(self.replica.all_tasks())?;
        let mut items: Vec<TaskItem> = all
            .values()
            .map(|task| {
                let mut item = item_from(task);
                if item.status == Status::Pending {
                    item.id = working_set.by_uuid(item.uuid);
                }
                item.urgency = urgency::urgency(&item, now);
                item
            })
            .collect();
        urgency::sort(&mut items);
        Ok(items)
    }

    /// Adds a pending task; `changes` must have a description.
    pub fn add(&mut self, changes: &Changes) -> Result<Uuid> {
        if changes
            .description
            .as_deref()
            .is_none_or(|d| d.trim().is_empty())
        {
            return Err(TaskError::NoDescription);
        }
        let uuid = Uuid::new_v4();
        let mut ops = undo_point();
        let mut task = self
            .runtime
            .block_on(self.replica.create_task(uuid, &mut ops))?;
        task.set_status(taskchampion::Status::Pending, &mut ops)?;
        task.set_entry(Some(Utc::now()), &mut ops)?;
        apply(&mut task, changes, &mut ops)?;
        self.commit(ops)?;
        Ok(uuid)
    }

    pub fn modify(&mut self, uuid: Uuid, changes: &Changes) -> Result<()> {
        if changes
            .description
            .as_deref()
            .is_some_and(|d| d.trim().is_empty())
        {
            return Err(TaskError::NoDescription);
        }
        self.edit(uuid, |task, ops| apply(task, changes, ops))
    }

    pub fn start(&mut self, uuid: Uuid) -> Result<()> {
        self.edit(uuid, |task, ops| Ok(task.start(ops)?))
    }

    pub fn stop(&mut self, uuid: Uuid) -> Result<()> {
        self.edit(uuid, |task, ops| Ok(task.stop(ops)?))
    }

    /// Completes the task, stopping it first if it's started.
    pub fn done(&mut self, uuid: Uuid) -> Result<()> {
        self.edit(uuid, |task, ops| {
            if task.is_active() {
                task.stop(ops)?;
            }
            Ok(task.done(ops)?)
        })
    }

    /// Marks the task deleted (Taskwarrior keeps it until it expires).
    pub fn delete(&mut self, uuid: Uuid) -> Result<()> {
        self.edit(uuid, |task, ops| {
            if task.is_active() {
                task.stop(ops)?;
            }
            Ok(task.set_status(taskchampion::Status::Deleted, ops)?)
        })
    }

    /// Reverts the last change. `false` if there was nothing to undo.
    pub fn undo(&mut self) -> Result<bool> {
        let ops = self.runtime.block_on(self.replica.get_undo_operations())?;
        Ok(self
            .runtime
            .block_on(self.replica.commit_reversed_operations(ops))?)
    }

    /// Connects to a sync target (no request is made yet).
    pub fn connect(&mut self, target: &SyncTarget) -> Result<Box<dyn Server>> {
        Ok(self
            .runtime
            .block_on(target.server_config().into_server())?)
    }

    /// Sends local changes to the server and applies the others' changes.
    pub fn sync(&mut self, server: &mut Box<dyn Server>) -> Result<()> {
        Ok(self.runtime.block_on(self.replica.sync(server, false))?)
    }

    /// Changes not yet sent to a sync server.
    pub fn unsynced(&mut self) -> Result<usize> {
        Ok(self.runtime.block_on(self.replica.num_local_operations())?)
    }

    fn edit(
        &mut self,
        uuid: Uuid,
        change: impl FnOnce(&mut Task, &mut Operations) -> Result<()>,
    ) -> Result<()> {
        let mut task = self
            .runtime
            .block_on(self.replica.get_task(uuid))?
            .ok_or(TaskError::NotFound(uuid))?;
        let mut ops = undo_point();
        change(&mut task, &mut ops)?;
        self.commit(ops)
    }

    fn commit(&mut self, ops: Operations) -> Result<()> {
        Ok(self.runtime.block_on(self.replica.commit_operations(ops))?)
    }
}

/// Operations starting with an undo point: each action undoes on its own.
fn undo_point() -> Operations {
    vec![Operation::UndoPoint]
}

fn apply(task: &mut Task, changes: &Changes, ops: &mut Operations) -> Result<()> {
    if let Some(d) = &changes.description {
        task.set_description(d.trim().to_owned(), ops)?;
    }
    if let Some(p) = &changes.project {
        task.set_value("project", p.clone(), ops)?;
    }
    if let Some(p) = changes.priority {
        task.set_value("priority", p.map(|p| Priority::as_str(p).to_owned()), ops)?;
    }
    if let Some(d) = changes.due {
        task.set_due(d, ops)?;
    }
    if let Some(w) = changes.wait {
        task.set_wait(w, ops)?;
    }
    if let Some(s) = changes.scheduled {
        task.set_scheduled(s, ops)?;
    }
    let tag = |name: &String| {
        Tag::from_str(name)
            .ok()
            .filter(Tag::is_user)
            .ok_or_else(|| TaskError::InvalidTag(name.clone()))
    };
    for name in &changes.add_tags {
        task.add_tag(&tag(name)?, ops)?;
    }
    for name in &changes.remove_tags {
        task.remove_tag(&tag(name)?, ops)?;
    }
    Ok(())
}

fn item_from(task: &Task) -> TaskItem {
    let status = match task.get_status() {
        taskchampion::Status::Pending => Status::Pending,
        taskchampion::Status::Completed => Status::Completed,
        taskchampion::Status::Deleted => Status::Deleted,
        taskchampion::Status::Recurring => Status::Recurring,
        _ => Status::Other,
    };
    let mut tags: Vec<String> = task
        .get_tags()
        .filter(Tag::is_user)
        .map(|t| t.to_string())
        .collect();
    tags.sort();
    let time = |prop: &str| -> Option<DateTime<Utc>> { task.get_timestamp(prop) };
    TaskItem {
        uuid: task.get_uuid(),
        id: None,
        status,
        description: task.get_description().to_owned(),
        project: task
            .get_value("project")
            .filter(|p| !p.is_empty())
            .map(str::to_owned),
        tags,
        priority: Priority::parse(task.get_priority()),
        entry: task.get_entry(),
        modified: task.get_modified(),
        due: task.get_due(),
        wait: task.get_wait(),
        scheduled: task.get_scheduled(),
        start: time("start"),
        end: time("end"),
        annotations: task
            .get_annotations()
            .map(|a| Annotation {
                entry: a.entry,
                description: a.description,
            })
            .collect(),
        depends: task.get_dependencies().collect(),
        blocked: task.is_blocked(),
        blocking: task.is_blocking(),
        urgency: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_changes;
    use taskchampion::chrono::Local;

    fn changes(s: &str) -> Changes {
        parse_changes(s, &Local::now()).unwrap()
    }

    fn find(store: &mut Store, uuid: Uuid) -> TaskItem {
        store
            .tasks()
            .unwrap()
            .into_iter()
            .find(|t| t.uuid == uuid)
            .unwrap()
    }

    #[test]
    fn lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        assert!(dir.path().join(DB_FILE).is_file());

        let a = store
            .add(&changes(
                "Fix drag project:lohtty.ui +ui pri:H due:tomorrow",
            ))
            .unwrap();
        let b = store.add(&changes("Write docs")).unwrap();
        let t = find(&mut store, a);
        assert_eq!(t.description, "Fix drag");
        assert_eq!(t.project.as_deref(), Some("lohtty.ui"));
        assert_eq!(t.tags, ["ui"]);
        assert_eq!(t.priority, Some(Priority::H));
        assert!(t.due.is_some() && t.entry.is_some());
        assert_eq!(t.status, Status::Pending);
        assert!(t.id.is_some());
        // Higher priority, tags and a due date: first.
        assert_eq!(store.tasks().unwrap()[0].uuid, a);

        store.modify(a, &changes("-ui +bug pri: project:")).unwrap();
        let t = find(&mut store, a);
        assert_eq!(t.tags, ["bug"]);
        assert_eq!(t.priority, None);
        assert_eq!(t.project, None);

        store.start(b).unwrap();
        assert!(find(&mut store, b).is_active());
        store.done(b).unwrap();
        let t = find(&mut store, b);
        assert_eq!(t.status, Status::Completed);
        assert!(!t.is_active() && t.end.is_some() && t.id.is_none());

        // Each action undoes on its own: back to started, not to pending.
        assert!(store.undo().unwrap());
        let t = find(&mut store, b);
        assert_eq!(t.status, Status::Pending);
        assert!(t.is_active());

        store.delete(a).unwrap();
        assert_eq!(find(&mut store, a).status, Status::Deleted);
        assert!(store.unsynced().unwrap() > 0);
    }

    #[test]
    fn reopen_keeps_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let uuid = Store::open(dir.path())
            .unwrap()
            .add(&changes("persist me"))
            .unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        assert_eq!(find(&mut store, uuid).id, Some(1));
    }

    #[test]
    fn two_replicas_sync_through_a_folder() {
        let server = tempfile::tempdir().unwrap();
        let target = SyncTarget::Folder(server.path().to_owned());
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut a = Store::open(a_dir.path()).unwrap();
        let mut b = Store::open(b_dir.path()).unwrap();
        let mut a_server = a.connect(&target).unwrap();
        let mut b_server = b.connect(&target).unwrap();

        let uuid = a.add(&changes("from a +x")).unwrap();
        assert!(a.unsynced().unwrap() > 0);
        a.sync(&mut a_server).unwrap();
        assert_eq!(a.unsynced().unwrap(), 0);
        b.sync(&mut b_server).unwrap();
        assert_eq!(find(&mut b, uuid).description, "from a");

        b.done(uuid).unwrap();
        b.sync(&mut b_server).unwrap();
        a.sync(&mut a_server).unwrap();
        assert_eq!(find(&mut a, uuid).status, Status::Completed);
    }

    #[test]
    fn refusals() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        assert_eq!(store.add(&changes("+x")), Err(TaskError::NoDescription));
        let missing = Uuid::new_v4();
        assert_eq!(store.done(missing), Err(TaskError::NotFound(missing)));
        let bad = Changes {
            add_tags: vec!["9lives".to_owned()],
            ..changes("x")
        };
        assert_eq!(
            store.add(&bad),
            Err(TaskError::InvalidTag("9lives".to_owned()))
        );
    }
}
