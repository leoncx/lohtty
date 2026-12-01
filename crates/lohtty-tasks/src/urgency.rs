//! Taskwarrior's urgency score, with its default coefficients, so tasks sort
//! the same way here as in `task next`.

use std::cmp::Ordering;

use taskchampion::chrono::{DateTime, Utc};

use crate::model::{Priority, Status, TaskItem};

const NEXT_TAG: f64 = 15.0;
const DUE: f64 = 12.0;
const BLOCKING: f64 = 8.0;
const PRIORITY_H: f64 = 6.0;
const PRIORITY_M: f64 = 3.9;
const PRIORITY_L: f64 = 1.8;
const SCHEDULED: f64 = 5.0;
const ACTIVE: f64 = 4.0;
const AGE: f64 = 2.0;
/// Days after which age stops adding urgency.
const AGE_MAX_DAYS: f64 = 365.0;
const ANNOTATIONS: f64 = 1.0;
const TAGS: f64 = 1.0;
const PROJECT: f64 = 1.0;
const WAITING: f64 = -3.0;
const BLOCKED: f64 = -5.0;

/// The urgency of a pending task; 0 for any other.
pub fn urgency(task: &TaskItem, now: DateTime<Utc>) -> f64 {
    if task.status != Status::Pending {
        return 0.0;
    }
    let mut u = 0.0;
    if task.tags.iter().any(|t| t == "next") {
        u += NEXT_TAG;
    }
    if let Some(due) = task.due {
        u += DUE * due_factor(due, now);
    }
    if task.blocking {
        u += BLOCKING;
    }
    u += match task.priority {
        Some(Priority::H) => PRIORITY_H,
        Some(Priority::M) => PRIORITY_M,
        Some(Priority::L) => PRIORITY_L,
        None => 0.0,
    };
    if task.scheduled.is_some_and(|s| s <= now) {
        u += SCHEDULED;
    }
    if task.is_active() {
        u += ACTIVE;
    }
    if let Some(entry) = task.entry {
        let days = days(now - entry);
        u += AGE * (days / AGE_MAX_DAYS).clamp(0.0, 1.0);
    }
    u += ANNOTATIONS * count_factor(task.annotations.len());
    u += TAGS * count_factor(task.tags.len());
    if task.project.is_some() {
        u += PROJECT;
    }
    if task.is_waiting(now) {
        u += WAITING;
    }
    if task.blocked {
        u += BLOCKED;
    }
    u
}

/// Most urgent first; ties by due date (sooner first, none last), then by
/// short id.
pub fn sort(tasks: &mut [TaskItem]) {
    tasks.sort_by(|a, b| {
        b.urgency
            .partial_cmp(&a.urgency)
            .unwrap_or(Ordering::Equal)
            .then_with(|| match (a.due, b.due) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            })
            .then_with(|| a.id.unwrap_or(usize::MAX).cmp(&b.id.unwrap_or(usize::MAX)))
    });
}

/// 0.2 two weeks or more before the due date, rising linearly to 1.0 a week
/// after it.
fn due_factor(due: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    let overdue = days(now - due);
    if overdue >= 7.0 {
        1.0
    } else if overdue >= -14.0 {
        (overdue + 14.0) * 0.8 / 21.0 + 0.2
    } else {
        0.2
    }
}

/// Taskwarrior's step for tags and annotations: 0, 0.8, 0.9, then 1.
fn count_factor(n: usize) -> f64 {
    match n {
        0 => 0.0,
        1 => 0.8,
        2 => 0.9,
        _ => 1.0,
    }
}

fn days(d: taskchampion::chrono::Duration) -> f64 {
    d.num_seconds() as f64 / 86_400.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::task;
    use taskchampion::chrono::Duration;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn plain_task_is_zero() {
        let t = task("a");
        assert!(close(urgency(&t, t.entry.unwrap()), 0.0));
    }

    #[test]
    fn due_curve() {
        let now = task("a").entry.unwrap();
        assert!(close(due_factor(now + Duration::days(30), now), 0.2));
        assert!(close(due_factor(now + Duration::days(14), now), 0.2));
        assert!(close(due_factor(now, now), 14.0 * 0.8 / 21.0 + 0.2));
        assert!(close(due_factor(now - Duration::days(7), now), 1.0));
        assert!(close(due_factor(now - Duration::days(30), now), 1.0));
    }

    #[test]
    fn adds_up() {
        let mut t = task("a");
        let now = t.entry.unwrap() + Duration::days(365 * 2);
        t.priority = Some(Priority::H);
        t.project = Some("p".to_owned());
        t.tags = vec!["next".to_owned(), "x".to_owned()];
        t.start = Some(now);
        // next 15 + H 6 + project 1 + tags 0.9 + active 4 + age 2 (capped)
        assert!(close(urgency(&t, now), 15.0 + 6.0 + 1.0 + 0.9 + 4.0 + 2.0));
        t.blocked = true;
        assert!(close(
            urgency(&t, now),
            15.0 + 6.0 + 1.0 + 0.9 + 4.0 + 2.0 - 5.0
        ));
        t.status = Status::Completed;
        assert!(close(urgency(&t, now), 0.0));
    }

    #[test]
    fn sorting() {
        let mut a = task("a");
        a.urgency = 1.0;
        let mut b = task("b");
        b.urgency = 5.0;
        let mut c = task("c");
        c.urgency = 1.0;
        c.due = Some(c.entry.unwrap());
        let mut tasks = vec![a, b, c];
        sort(&mut tasks);
        let order: Vec<_> = tasks.iter().map(|t| t.description.as_str()).collect();
        assert_eq!(order, ["b", "c", "a"]);
    }
}
