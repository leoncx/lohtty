//! A plain copy of a task, detached from the database, for the UI.

use taskchampion::Uuid;
use taskchampion::chrono::{DateTime, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    L,
    M,
    H,
}

impl Priority {
    /// `H`, `M`, `L`, in any case, or the words `high`, `medium`, `low`.
    pub fn parse(s: &str) -> Option<Priority> {
        match s.to_ascii_lowercase().as_str() {
            "h" | "high" => Some(Priority::H),
            "m" | "medium" => Some(Priority::M),
            "l" | "low" => Some(Priority::L),
            _ => None,
        }
    }

    /// The value Taskwarrior stores.
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::H => "H",
            Priority::M => "M",
            Priority::L => "L",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Pending,
    Completed,
    Deleted,
    /// The template of a recurring task (its instances are pending).
    Recurring,
    /// A status this version doesn't know; such tasks are left alone.
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub entry: DateTime<Utc>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskItem {
    pub uuid: Uuid,
    /// The short number Taskwarrior shows (`task 3 done`); pending tasks only.
    pub id: Option<usize>,
    pub status: Status,
    pub description: String,
    /// Dotted for sub-projects: `lohtty.ui`.
    pub project: Option<String>,
    /// User tags, sorted.
    pub tags: Vec<String>,
    pub priority: Option<Priority>,
    pub entry: Option<DateTime<Utc>>,
    pub modified: Option<DateTime<Utc>>,
    pub due: Option<DateTime<Utc>>,
    pub wait: Option<DateTime<Utc>>,
    pub scheduled: Option<DateTime<Utc>>,
    /// Set while the task is started.
    pub start: Option<DateTime<Utc>>,
    /// When it was completed or deleted.
    pub end: Option<DateTime<Utc>>,
    pub annotations: Vec<Annotation>,
    pub depends: Vec<Uuid>,
    /// Depends on a task that isn't done.
    pub blocked: bool,
    /// A pending task depends on it.
    pub blocking: bool,
    /// Computed when the snapshot is taken; see [`crate::urgency`].
    pub urgency: f64,
}

impl TaskItem {
    pub fn is_active(&self) -> bool {
        self.start.is_some()
    }

    /// Pending, but hidden until its `wait` date.
    pub fn is_waiting(&self, now: DateTime<Utc>) -> bool {
        self.status == Status::Pending && self.wait.is_some_and(|w| w > now)
    }

    pub fn is_overdue(&self, now: DateTime<Utc>) -> bool {
        self.status == Status::Pending && self.due.is_some_and(|d| d < now)
    }

    /// In `project` or one of its sub-projects.
    pub fn in_project(&self, project: &str) -> bool {
        self.project
            .as_deref()
            .is_some_and(|p| is_within(p, project))
    }
}

/// Whether `project` is `parent` or below it: `a.b` is within `a`, `ab` isn't.
pub fn is_within(project: &str, parent: &str) -> bool {
    project
        .strip_prefix(parent)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_parse() {
        assert_eq!(Priority::parse("h"), Some(Priority::H));
        assert_eq!(Priority::parse("Medium"), Some(Priority::M));
        assert_eq!(Priority::parse("x"), None);
        assert!(Priority::H > Priority::L);
    }

    #[test]
    fn within() {
        assert!(is_within("a", "a"));
        assert!(is_within("a.b.c", "a.b"));
        assert!(!is_within("ab", "a"));
        assert!(!is_within("a", "a.b"));
    }
}
