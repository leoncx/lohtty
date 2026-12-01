//! Tasks, Taskwarrior-style, without Taskwarrior installed.
//!
//! The storage (and later the sync) is TaskChampion, the engine of
//! Taskwarrior 3, linked in: the database is the same file `task` uses, so
//! both can share it, and this works on Windows where Taskwarrior doesn't.
//! What the `task` command line does on top is rebuilt here, for the subset
//! the UI needs:
//! - [`parse`]: the add/modify line (`Fix drag due:fri +ui pri:H`);
//! - [`dates`]: `due:` values (`tomorrow`, `eow`, `fri`, `3d`, ISO dates);
//! - [`filter`]: which tasks to show (`project:x +bug due.before:eow`);
//! - [`urgency`]: Taskwarrior's score, to sort as `task next` does;
//! - [`project`]: the project tree, and a directory's project.
//!
//! [`Store`] is the blocking database API; [`Worker`] runs it on its own
//! thread for the UI. No gpui here.

pub mod dates;
pub mod filter;
mod model;
pub mod parse;
pub mod project;
mod store;
pub mod sync;
pub mod urgency;
mod worker;

pub use filter::Filter;
pub use model::{Annotation, Priority, Status, TaskItem, is_within};
pub use parse::{Changes, ParseError, edit_line, parse_changes, parse_edit};
pub use project::{PROJECT_FILE, ProjectNode, project_for_dir, project_tree};
pub use store::{DB_FILE, Store, TaskError, default_data_dir};
pub use sync::{SyncSettings, SyncState, SyncTarget};
pub use taskchampion::Uuid;
pub use taskchampion::chrono;
pub use worker::{Command, Snapshot, Update, Worker, WorkerOptions};

#[cfg(test)]
mod test_util {
    use taskchampion::Uuid;
    use taskchampion::chrono::{DateTime, FixedOffset, TimeZone};

    use crate::model::{Status, TaskItem};

    /// Tuesday 1 December 2026, 15:30 in UTC+1.
    pub(crate) fn now_fixed() -> DateTime<FixedOffset> {
        FixedOffset::east_opt(3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 1, 15, 30, 0)
            .unwrap()
    }

    /// A pending task created at [`now_fixed`], with nothing else set.
    pub(crate) fn task(description: &str) -> TaskItem {
        TaskItem {
            uuid: Uuid::new_v4(),
            id: None,
            status: Status::Pending,
            description: description.to_owned(),
            project: None,
            tags: Vec::new(),
            priority: None,
            entry: Some(now_fixed().to_utc()),
            modified: None,
            due: None,
            wait: None,
            scheduled: None,
            start: None,
            end: None,
            annotations: Vec::new(),
            depends: Vec::new(),
            blocked: false,
            blocking: false,
            urgency: 0.0,
        }
    }
}
