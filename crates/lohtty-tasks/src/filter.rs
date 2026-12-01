//! Which tasks to show, from a line like `project:lohtty +bug due.before:eow`.
//!
//! Every term must match (AND):
//! - `project:x` matches `x` and its sub-projects; `project:` matches tasks
//!   without a project;
//! - `+tag`, `-tag`; virtual tags `+ACTIVE`, `+OVERDUE`, `+TODAY`,
//!   `+BLOCKED`, `+BLOCKING`, `+WAITING` (and their `-` forms);
//! - `status:pending|completed|deleted|waiting|all`;
//! - `priority:H` (`pri:`), `priority:` for none;
//! - `due.before:<date>`, `due.after:<date>`;
//! - any other word: in the description or an annotation, ignoring case.
//!
//! Without a `status:` term, only pending tasks that aren't waiting are
//! shown, as in Taskwarrior's `next` report (`+WAITING` shows the waiting
//! ones).

use taskchampion::chrono::{DateTime, TimeZone, Utc};

use crate::dates::parse_date;
use crate::model::{Priority, Status, TaskItem};
use crate::parse::{Key, ParseError, TagWord, tag_word};

#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    terms: Vec<Term>,
    status: StatusFilter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusFilter {
    /// No `status:` term: pending and not waiting.
    Default,
    Pending,
    Completed,
    Deleted,
    Waiting,
    All,
}

#[derive(Debug, Clone, PartialEq)]
enum Term {
    Project(Option<String>),
    Tag(String, bool),
    Virtual(Virtual, bool),
    Priority(Option<Priority>),
    DueBefore(DateTime<Utc>),
    DueAfter(DateTime<Utc>),
    /// Lower case.
    Word(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Virtual {
    Active,
    Overdue,
    /// Due between these two instants: today, in the zone of the parse.
    Today(DateTime<Utc>, DateTime<Utc>),
    Blocked,
    Blocking,
    Waiting,
}

impl Default for Filter {
    /// Pending tasks that aren't waiting.
    fn default() -> Filter {
        Filter {
            terms: Vec::new(),
            status: StatusFilter::Default,
        }
    }
}

impl Filter {
    /// Parses a filter line, dates relative to `now` (the user's zone).
    pub fn parse<Tz: TimeZone>(input: &str, now: &DateTime<Tz>) -> Result<Filter, ParseError> {
        let mut filter = Filter::default();
        for token in input.split_whitespace() {
            if let Some((key, value)) = token.split_once(':') {
                let date = || {
                    parse_date(value, now)
                        .ok_or_else(|| ParseError::new(token, "not a date this understands"))
                };
                match key.to_ascii_lowercase().as_str() {
                    "due.before" | "due.below" => {
                        filter.terms.push(Term::DueBefore(date()?));
                        continue;
                    }
                    "due.after" | "due.above" => {
                        filter.terms.push(Term::DueAfter(date()?));
                        continue;
                    }
                    _ => {}
                }
                match Key::parse(key) {
                    Some(Key::Project) => {
                        let p = (!value.is_empty()).then(|| value.to_owned());
                        filter.terms.push(Term::Project(p));
                        continue;
                    }
                    Some(Key::Priority) => {
                        let p =
                            match value {
                                "" => None,
                                v => Some(Priority::parse(v).ok_or_else(|| {
                                    ParseError::new(token, "priority is H, M or L")
                                })?),
                            };
                        filter.terms.push(Term::Priority(p));
                        continue;
                    }
                    Some(Key::Status) => {
                        filter.status = match value.to_ascii_lowercase().as_str() {
                            "pending" => StatusFilter::Pending,
                            "completed" => StatusFilter::Completed,
                            "deleted" => StatusFilter::Deleted,
                            "waiting" => StatusFilter::Waiting,
                            "all" | "any" => StatusFilter::All,
                            _ => {
                                return Err(ParseError::new(
                                    token,
                                    "status is pending, completed, deleted, waiting or all",
                                ));
                            }
                        };
                        continue;
                    }
                    Some(_) => {
                        return Err(ParseError::new(
                            token,
                            "use due.before: or due.after: to filter on dates",
                        ));
                    }
                    None => {}
                }
            }
            let tag = match token.as_bytes().first() {
                Some(b'+') => Some((true, &token[1..])),
                Some(b'-') => Some((false, &token[1..])),
                _ => None,
            };
            if let Some((with, name)) = tag {
                match tag_word(name) {
                    TagWord::User(name) => {
                        filter.terms.push(Term::Tag(name, with));
                        continue;
                    }
                    TagWord::Virtual(name) => {
                        let v = match name.as_str() {
                            "ACTIVE" => Virtual::Active,
                            "OVERDUE" => Virtual::Overdue,
                            "TODAY" => {
                                let today = parse_date("today", now);
                                let tomorrow = parse_date("tomorrow", now);
                                match (today, tomorrow) {
                                    (Some(a), Some(b)) => Virtual::Today(a, b),
                                    _ => return Err(ParseError::new(token, "no today here")),
                                }
                            }
                            "BLOCKED" => Virtual::Blocked,
                            "BLOCKING" => Virtual::Blocking,
                            "WAITING" => Virtual::Waiting,
                            _ => return Err(ParseError::new(token, "unknown virtual tag")),
                        };
                        filter.terms.push(Term::Virtual(v, with));
                        continue;
                    }
                    TagWord::NotATag => {}
                }
            }
            filter.terms.push(Term::Word(token.to_lowercase()));
        }
        Ok(filter)
    }

    pub fn matches(&self, task: &TaskItem, now: DateTime<Utc>) -> bool {
        let wants_waiting = self.terms.contains(&Term::Virtual(Virtual::Waiting, true));
        let status_ok = match self.status {
            StatusFilter::Default if wants_waiting => task.status == Status::Pending,
            StatusFilter::Default => task.status == Status::Pending && !task.is_waiting(now),
            StatusFilter::Pending => task.status == Status::Pending,
            StatusFilter::Completed => task.status == Status::Completed,
            StatusFilter::Deleted => task.status == Status::Deleted,
            StatusFilter::Waiting => task.is_waiting(now),
            StatusFilter::All => true,
        };
        status_ok && self.terms.iter().all(|term| term_matches(term, task, now))
    }

    /// The tasks that match, in the order given.
    pub fn apply<'a>(
        &'a self,
        tasks: &'a [TaskItem],
        now: DateTime<Utc>,
    ) -> impl Iterator<Item = &'a TaskItem> + 'a {
        tasks.iter().filter(move |t| self.matches(t, now))
    }
}

fn term_matches(term: &Term, task: &TaskItem, now: DateTime<Utc>) -> bool {
    match term {
        Term::Project(Some(p)) => task.in_project(p),
        Term::Project(None) => task.project.is_none(),
        Term::Tag(name, with) => task.tags.contains(name) == *with,
        Term::Virtual(v, with) => {
            let has = match v {
                Virtual::Active => task.is_active(),
                Virtual::Overdue => task.is_overdue(now),
                Virtual::Today(start, end) => task.due.is_some_and(|d| d >= *start && d < *end),
                Virtual::Blocked => task.blocked,
                Virtual::Blocking => task.blocking,
                Virtual::Waiting => task.is_waiting(now),
            };
            has == *with
        }
        Term::Priority(p) => task.priority == *p,
        Term::DueBefore(t) => task.due.is_some_and(|d| d < *t),
        Term::DueAfter(t) => task.due.is_some_and(|d| d > *t),
        Term::Word(w) => {
            task.description.to_lowercase().contains(w)
                || task
                    .annotations
                    .iter()
                    .any(|a| a.description.to_lowercase().contains(w))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Annotation;
    use crate::test_util::{now_fixed, task};

    fn parse(s: &str) -> Filter {
        Filter::parse(s, &now_fixed()).unwrap()
    }

    fn keeps(filter: &str, t: &TaskItem) -> bool {
        parse(filter).matches(t, now_fixed().to_utc())
    }

    #[test]
    fn default_hides_done_and_waiting() {
        let pending = task("a");
        let mut done = task("b");
        done.status = Status::Completed;
        let mut waiting = task("c");
        waiting.wait = parse_date("3d", &now_fixed());
        assert!(keeps("", &pending));
        assert!(!keeps("", &done));
        assert!(!keeps("", &waiting));
        assert!(keeps("+WAITING", &waiting));
        assert!(!keeps("+WAITING", &pending));
        assert!(keeps("status:completed", &done));
        assert!(keeps("status:all", &done));
    }

    #[test]
    fn project_hierarchy() {
        let mut t = task("a");
        t.project = Some("lohtty.ui".to_owned());
        assert!(keeps("project:lohtty", &t));
        assert!(keeps("pro:lohtty.ui", &t));
        assert!(!keeps("project:loh", &t));
        assert!(!keeps("project:", &t));
        assert!(keeps("project:", &task("b")));
    }

    #[test]
    fn tags_and_virtual_tags() {
        let mut t = task("a");
        t.tags = vec!["bug".to_owned()];
        t.start = Some(now_fixed().to_utc());
        assert!(keeps("+bug", &t));
        assert!(!keeps("-bug", &t));
        assert!(keeps("+ACTIVE -BLOCKED", &t));
        assert!(!keeps("+OVERDUE", &t));
        t.due = parse_date("eod", &now_fixed());
        assert!(keeps("+TODAY", &t));
        t.due = parse_date("-1h", &now_fixed());
        assert!(keeps("+OVERDUE +TODAY", &t));
    }

    #[test]
    fn dates_priority_words() {
        let mut t = task("Fix the ConPTY extract");
        t.due = parse_date("fri", &now_fixed());
        t.priority = Some(Priority::H);
        t.annotations.push(Annotation {
            entry: now_fixed().to_utc(),
            description: "see Issue 42".to_owned(),
        });
        assert!(keeps("due.before:eow due.after:today", &t));
        assert!(!keeps("due.before:tomorrow", &t));
        assert!(keeps("pri:h conpty", &t));
        assert!(keeps("issue", &t));
        assert!(!keeps("pri:", &t));
        assert!(!keeps("conpty missing", &t));
    }

    #[test]
    fn errors() {
        let err = |s: &str| Filter::parse(s, &now_fixed()).unwrap_err().token;
        assert_eq!(err("due.before:never"), "due.before:never");
        assert_eq!(err("status:open"), "status:open");
        assert_eq!(err("+URGENT"), "+URGENT");
        assert_eq!(err("due:fri"), "due:fri");
    }
}
