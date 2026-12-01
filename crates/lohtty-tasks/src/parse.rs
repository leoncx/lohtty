//! The line typed to add or change a task, in Taskwarrior's syntax:
//! `Fix tab drag due:fri +ui -old pri:H project:lohtty.ui`.
//!
//! - `project:`/`proj:`/`pro:`, `priority:`/`pri:`, `due:`, `wait:`,
//!   `scheduled:`/`sched:`/`sch:` set an attribute; an empty value
//!   (`due:`) clears it;
//! - `+tag` adds a tag, `-tag` removes one;
//! - every other word is the description, including `key:value` words whose
//!   key isn't one of the above (so a URL stays in the description).

use std::str::FromStr;

use taskchampion::Tag;
use taskchampion::chrono::{DateTime, TimeZone, Utc};

use crate::dates::parse_date;
use crate::model::Priority;

/// What to set on a task. `None` leaves a field alone; `Some(None)` clears
/// it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    pub description: Option<String>,
    pub project: Option<Option<String>>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<String>,
    pub priority: Option<Option<Priority>>,
    pub due: Option<Option<DateTime<Utc>>>,
    pub wait: Option<Option<DateTime<Utc>>>,
    pub scheduled: Option<Option<DateTime<Utc>>>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        *self == Changes::default()
    }
}

/// A word that couldn't be understood; the message is for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{token}: {reason}")]
pub struct ParseError {
    pub token: String,
    pub reason: String,
}

impl ParseError {
    pub(crate) fn new(token: &str, reason: impl Into<String>) -> ParseError {
        ParseError {
            token: token.to_owned(),
            reason: reason.into(),
        }
    }
}

/// The attributes the add and filter syntaxes know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Project,
    Priority,
    Due,
    Wait,
    Scheduled,
    Status,
}

impl Key {
    pub(crate) fn parse(s: &str) -> Option<Key> {
        Some(match s.to_ascii_lowercase().as_str() {
            "project" | "proj" | "pro" => Key::Project,
            "priority" | "pri" => Key::Priority,
            "due" => Key::Due,
            "wait" => Key::Wait,
            "scheduled" | "sched" | "sch" => Key::Scheduled,
            "status" => Key::Status,
            _ => return None,
        })
    }
}

/// How a `+word` or `-word` reads as a tag.
pub(crate) enum TagWord {
    User(String),
    /// Upper case, like `+ACTIVE`: a virtual tag, computed, never set.
    Virtual(String),
    /// Not a tag (`-5`, `+`): a plain word.
    NotATag,
}

pub(crate) fn tag_word(name: &str) -> TagWord {
    match Tag::from_str(name) {
        Ok(tag) if tag.is_user() => TagWord::User(name.to_owned()),
        Ok(_) => TagWord::Virtual(name.to_owned()),
        Err(_) if !name.is_empty() && name.chars().all(|c| c.is_ascii_uppercase()) => {
            TagWord::Virtual(name.to_owned())
        }
        Err(_) => TagWord::NotATag,
    }
}

/// Parses an add or modify line, dates relative to `now` (the user's zone).
pub fn parse_changes<Tz: TimeZone>(input: &str, now: &DateTime<Tz>) -> Result<Changes, ParseError> {
    let mut changes = Changes::default();
    let mut words = Vec::new();
    for token in input.split_whitespace() {
        if let Some((key, value)) = token.split_once(':')
            && let Some(key) = Key::parse(key)
        {
            let date = || -> Result<Option<DateTime<Utc>>, ParseError> {
                if value.is_empty() {
                    return Ok(None);
                }
                parse_date(value, now)
                    .map(Some)
                    .ok_or_else(|| ParseError::new(token, "not a date this understands"))
            };
            match key {
                Key::Project => {
                    changes.project = Some((!value.is_empty()).then(|| value.to_owned()));
                }
                Key::Priority => {
                    let p = match value {
                        "" => None,
                        v => Some(
                            Priority::parse(v)
                                .ok_or_else(|| ParseError::new(token, "priority is H, M or L"))?,
                        ),
                    };
                    changes.priority = Some(p);
                }
                Key::Due => changes.due = Some(date()?),
                Key::Wait => changes.wait = Some(date()?),
                Key::Scheduled => changes.scheduled = Some(date()?),
                Key::Status => {
                    return Err(ParseError::new(
                        token,
                        "use done or delete to change status",
                    ));
                }
            }
            continue;
        }
        let tag = match token.as_bytes().first() {
            Some(b'+') => Some((true, &token[1..])),
            Some(b'-') => Some((false, &token[1..])),
            _ => None,
        };
        if let Some((add, name)) = tag {
            match tag_word(name) {
                TagWord::User(name) => {
                    let (to, from) = if add {
                        (&mut changes.add_tags, &mut changes.remove_tags)
                    } else {
                        (&mut changes.remove_tags, &mut changes.add_tags)
                    };
                    from.retain(|t| *t != name);
                    if !to.contains(&name) {
                        to.push(name);
                    }
                    continue;
                }
                TagWord::Virtual(_) => {
                    return Err(ParseError::new(token, "upper-case tags are reserved"));
                }
                TagWord::NotATag => {}
            }
        }
        words.push(token);
    }
    if !words.is_empty() {
        changes.description = Some(words.join(" "));
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use taskchampion::chrono::FixedOffset;

    fn now() -> DateTime<FixedOffset> {
        FixedOffset::east_opt(3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 1, 15, 30, 0)
            .unwrap()
    }

    fn parse(s: &str) -> Changes {
        parse_changes(s, &now()).unwrap()
    }

    #[test]
    fn full_line() {
        let c = parse("Fix tab drag due:fri +ui pri:H project:lohtty.ui on Linux");
        assert_eq!(c.description.as_deref(), Some("Fix tab drag on Linux"));
        assert_eq!(c.project, Some(Some("lohtty.ui".to_owned())));
        assert_eq!(c.add_tags, ["ui"]);
        assert_eq!(c.priority, Some(Some(Priority::H)));
        assert_eq!(c.due, Some(parse_date("fri", &now())));
    }

    #[test]
    fn abbreviations_and_clearing() {
        let c = parse("pro:x sch:tomorrow wait: pri: due:");
        assert_eq!(c.description, None);
        assert_eq!(c.project, Some(Some("x".to_owned())));
        assert!(c.scheduled.is_some_and(|s| s.is_some()));
        assert_eq!(c.wait, Some(None));
        assert_eq!(c.priority, Some(None));
        assert_eq!(c.due, Some(None));
        assert_eq!(parse("project:").project, Some(None));
    }

    #[test]
    fn tags() {
        let c = parse("+a -b +a -a");
        assert!(c.add_tags.is_empty());
        assert_eq!(c.remove_tags, ["b", "a"]);
    }

    #[test]
    fn plain_words_stay_in_description() {
        let c = parse("see https://x.org/a:b -5 + c++ note:later");
        assert_eq!(
            c.description.as_deref(),
            Some("see https://x.org/a:b -5 + c++ note:later")
        );
        assert!(c.add_tags.is_empty() && c.remove_tags.is_empty());
    }

    #[test]
    fn errors() {
        let err = |s: &str| parse_changes(s, &now()).unwrap_err();
        assert_eq!(err("x due:someday").token, "due:someday");
        assert_eq!(err("x pri:urgent").token, "pri:urgent");
        assert_eq!(err("x +ACTIVE").token, "+ACTIVE");
        assert_eq!(err("x status:done").token, "status:done");
    }

    #[test]
    fn empty() {
        assert!(parse("   ").is_empty());
    }
}
