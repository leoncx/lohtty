//! Tasks on the title bar: the chip's content and tooltip, and the quick-add
//! box (Ctrl+Shift+A). The tasks themselves live in `lohtty-tasks`.

use gpui::{
    AnyView, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, MouseButton, Render, Rgba, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use lohtty_tasks::chrono::{DateTime, Local, Timelike, Utc};
use lohtty_tasks::{
    Changes, Filter, ParseError, Priority, Snapshot, Status, SyncState, TaskItem, dates,
    parse_changes,
};
use lohtty_theme::Theme;

use crate::colors::{mix, to_rgba};
use crate::settings::{Palette, field_style};
use crate::text_field::{TextField, TextFieldEvent};

/// Tasks listed in the chip's tooltip.
const TOOLTIP_TASKS: usize = 6;
/// Longest text taken from the terminal selection into quick add.
const MAX_PREFILL: usize = 200;

// --- What the chip shows ------------------------------------------------------

/// The tasks the chip is about: the pane's project, or all.
pub struct Scope<'a> {
    pub project: Option<&'a str>,
    /// Pending and not waiting, most urgent first.
    pub tasks: Vec<&'a TaskItem>,
    pub completed: usize,
    pub overdue: usize,
}

pub fn scope<'a>(
    snapshot: &'a Snapshot,
    project: Option<&'a str>,
    now: DateTime<Utc>,
) -> Scope<'a> {
    let in_scope = |t: &TaskItem| project.is_none_or(|p| t.in_project(p));
    let filter = Filter::default();
    let tasks: Vec<&TaskItem> = snapshot
        .tasks
        .iter()
        .filter(|t| in_scope(t) && filter.matches(t, now))
        .collect();
    let completed = snapshot
        .tasks
        .iter()
        .filter(|t| t.status == Status::Completed && in_scope(t))
        .count();
    let overdue = tasks.iter().filter(|t| t.is_overdue(now)).count();
    Scope {
        project,
        tasks,
        completed,
        overdue,
    }
}

/// The started task to show: in the pane's project if one is, else the one
/// started last.
pub fn active_task<'a>(snapshot: &'a Snapshot, project: Option<&str>) -> Option<&'a TaskItem> {
    let started = || {
        snapshot
            .tasks
            .iter()
            .filter(|t| t.status == Status::Pending && t.is_active())
    };
    project
        .and_then(|p| {
            started()
                .filter(|t| t.in_project(p))
                .max_by_key(|t| t.start)
        })
        .or_else(|| started().max_by_key(|t| t.start))
}

/// Time since a task was started: `45s`, `12m`, `1h05`, `2d3h`.
pub fn elapsed(start: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - start).num_seconds().max(0);
    let (m, h, d) = (secs / 60, secs / 3600, secs / 86_400);
    if secs < 60 {
        format!("{secs}s")
    } else if h == 0 {
        format!("{m}m")
    } else if d == 0 {
        format!("{h}h{:02}", m % 60)
    } else {
        format!("{d}d{}h", h % 24)
    }
}

/// How syncing goes, in words; `None` when there's no sync.
pub fn sync_text(state: &SyncState, unsynced: usize, now: DateTime<Utc>) -> Option<String> {
    let pending = match unsynced {
        0 => String::new(),
        1 => " \u{00B7} 1 change to send".to_owned(),
        n => format!(" \u{00B7} {n} changes to send"),
    };
    Some(match state {
        SyncState::Off => return None,
        SyncState::Syncing => "Syncing\u{2026}".to_owned(),
        SyncState::Synced(at) => format!("Synced {} ago{pending}", elapsed(*at, now)),
        SyncState::Failed { error, at } => {
            format!("Sync failed {} ago: {error}{pending}", elapsed(*at, now))
        }
    })
}

/// A date as the user reads it: `Fri 4 Dec`, with the time unless it's
/// midnight.
fn local_date(date: DateTime<Utc>) -> String {
    let local = date.with_timezone(&Local);
    if local.hour() == 0 && local.minute() == 0 {
        local.format("%a %-d %b").to_string()
    } else {
        local.format("%a %-d %b %H:%M").to_string()
    }
}

/// Colors for tasks, from the theme.
#[derive(Clone, Copy)]
pub(crate) struct TaskColors {
    pub fg: Rgba,
    pub muted: Rgba,
    pub bg: Rgba,
    pub border: Rgba,
    pub chip: Rgba,
    pub red: Rgba,
    pub yellow: Rgba,
    pub green: Rgba,
    pub blue: Rgba,
}

impl TaskColors {
    pub(crate) fn new(t: &Theme) -> Self {
        Self {
            fg: to_rgba(t.foreground),
            muted: to_rgba(mix(t.foreground, t.background, 0.45)),
            bg: to_rgba(mix(t.background, t.foreground, 0.1)),
            border: to_rgba(mix(t.background, t.foreground, 0.25)),
            chip: to_rgba(mix(t.background, t.foreground, 0.16)),
            red: to_rgba(t.ansi[1]),
            yellow: to_rgba(t.ansi[3]),
            green: to_rgba(t.ansi[2]),
            blue: to_rgba(t.ansi[4]),
        }
    }

    pub(crate) fn priority(&self, p: Priority) -> Rgba {
        match p {
            Priority::H => self.red,
            Priority::M => self.yellow,
            Priority::L => self.muted,
        }
    }
}

// --- Chip tooltip -------------------------------------------------------------

/// The most urgent tasks of the chip's scope.
pub struct TasksTooltip {
    title: String,
    summary: String,
    rows: Vec<TooltipRow>,
    more: usize,
    active: Option<String>,
    sync: Option<String>,
    hint: SharedString,
    colors: TaskColors,
}

#[derive(Clone)]
struct TooltipRow {
    id: String,
    description: String,
    priority: Option<Priority>,
    due: Option<(String, bool)>,
    active: bool,
}

impl TasksTooltip {
    /// A tooltip builder for [`gpui::StatefulInteractiveElement::tooltip`].
    pub fn build(
        scope: &Scope<'_>,
        active: Option<&TaskItem>,
        sync: Option<String>,
        hint: SharedString,
        theme: &Theme,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let now = Utc::now();
        let local_now = Local::now();
        let title = scope.project.unwrap_or("All projects").to_owned();
        let summary = format!(
            "{} pending \u{00B7} {} done{}",
            scope.tasks.len(),
            scope.completed,
            match scope.overdue {
                0 => String::new(),
                n => format!(" \u{00B7} {n} overdue"),
            }
        );
        let rows: Vec<TooltipRow> = scope
            .tasks
            .iter()
            .take(TOOLTIP_TASKS)
            .map(|t| TooltipRow {
                id: t.id.map(|i| i.to_string()).unwrap_or_default(),
                description: t.description.clone(),
                priority: t.priority,
                due: t
                    .due
                    .map(|d| (dates::relative_label(d, &local_now), t.is_overdue(now))),
                active: t.is_active(),
            })
            .collect();
        let more = scope.tasks.len().saturating_sub(TOOLTIP_TASKS);
        let active = active.map(|t| {
            let since = t.start.map(|s| elapsed(s, now)).unwrap_or_default();
            format!("Started {since} ago: {}", t.description)
        });
        let colors = TaskColors::new(theme);
        move |_, cx| {
            cx.new(|_| TasksTooltip {
                title: title.clone(),
                summary: summary.clone(),
                rows: rows.clone(),
                more,
                active: active.clone(),
                sync: sync.clone(),
                hint: hint.clone(),
                colors,
            })
            .into()
        }
    }
}

impl Render for TasksTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.colors;
        let rows = self.rows.iter().map(|r| {
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(
                    div()
                        .w(px(22.0))
                        .flex_none()
                        .text_color(c.muted)
                        .child(r.id.clone()),
                )
                .child(
                    div().w(px(10.0)).flex_none().children(
                        r.priority
                            .map(|p| div().text_color(c.priority(p)).child(p.as_str())),
                    ),
                )
                .child(
                    div()
                        .max_w(px(260.0))
                        .truncate()
                        .when(r.active, |el| el.text_color(c.green))
                        .child(r.description.clone()),
                )
                .children(r.due.clone().map(|(label, overdue)| {
                    div()
                        .flex_none()
                        .text_color(if overdue { c.red } else { c.muted })
                        .child(label)
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(c.border)
            .bg(c.bg)
            .text_color(c.fg)
            .text_xs()
            .shadow_md()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(div().child(self.title.clone()))
                    .child(div().text_color(c.muted).child(self.summary.clone())),
            )
            .children(
                self.active
                    .clone()
                    .map(|a| div().text_color(c.green).child(a)),
            )
            .children(rows)
            .when(self.more > 0, |el| {
                el.child(
                    div()
                        .text_color(c.muted)
                        .child(format!("and {} more", self.more)),
                )
            })
            .when(self.rows.is_empty(), |el| {
                el.child(div().text_color(c.muted).child("Nothing pending"))
            })
            .children(
                self.sync
                    .clone()
                    .map(|s| div().text_color(c.muted).child(s)),
            )
            .child(div().text_color(c.muted).child(self.hint.clone()))
    }
}

// --- Quick add ----------------------------------------------------------------

pub enum QuickAddEvent {
    Add { changes: Changes, start: bool },
    Close,
}

/// A one-line box to add a task in Taskwarrior's syntax, with chips showing
/// how the line is understood.
pub struct QuickAdd {
    field: Entity<TextField>,
    /// The pane's project, used when the line names none.
    default_project: Option<String>,
    parsed: Result<Changes, ParseError>,
    /// Shift was held on the Enter that submits: add and start.
    start: bool,
    /// Shown after a submit that can't add (no description).
    problem: Option<&'static str>,
    shortcut: Option<SharedString>,
    theme: Theme,
    _subscription: Subscription,
}

impl EventEmitter<QuickAddEvent> for QuickAdd {}

impl QuickAdd {
    pub fn new(
        prefill: Option<String>,
        default_project: Option<String>,
        shortcut: Option<SharedString>,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = prefill.map(|t| prefill_text(&t)).unwrap_or_default();
        let field = cx.new(|cx| {
            TextField::new(
                text.clone(),
                "Description, then project:x +tag due:fri pri:H",
                field_style(&theme),
                cx,
            )
        });
        let subscription = cx.subscribe_in(&field, window, Self::on_field_event);
        Self {
            field,
            default_project,
            parsed: parse_changes(&text, &Local::now()),
            start: false,
            problem: None,
            shortcut,
            theme,
            _subscription: subscription,
        }
    }

    fn on_field_event(
        &mut self,
        _: &Entity<TextField>,
        event: &TextFieldEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextFieldEvent::Changed => {
                let text = self.field.read(cx).text().to_owned();
                self.parsed = parse_changes(&text, &Local::now());
                self.problem = None;
                cx.notify();
            }
            TextFieldEvent::Submit => self.submit(cx),
            TextFieldEvent::Cancel => cx.emit(QuickAddEvent::Close),
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Ok(changes) = &self.parsed else {
            return;
        };
        if changes.description.is_none() {
            self.problem = Some("A task needs a description");
            cx.notify();
            return;
        }
        let mut changes = changes.clone();
        if changes.project.is_none() {
            changes.project = Some(self.default_project.clone());
        }
        cx.emit(QuickAddEvent::Add {
            changes,
            start: self.start,
        });
    }

    /// Notes whether Shift is held on Enter, before the field turns Enter
    /// into a submit.
    fn capture_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.start = ev.keystroke.key == "enter" && ev.keystroke.modifiers.shift;
    }
}

/// The first line of the selection, trimmed and shortened, then a space to
/// type attributes after.
fn prefill_text(selection: &str) -> String {
    let line = selection.lines().map(str::trim).find(|l| !l.is_empty());
    let Some(line) = line else {
        return String::new();
    };
    let mut text: String = line.chars().take(MAX_PREFILL).collect();
    text.push(' ');
    text
}

/// The chips for what a line sets, in order: (label, color).
fn chips(changes: &Changes, default_project: Option<&str>, c: &TaskColors) -> Vec<(String, Rgba)> {
    let mut out = Vec::new();
    match (&changes.project, default_project) {
        (Some(Some(p)), _) => out.push((format!("project {p}"), c.blue)),
        (Some(None), _) => out.push(("no project".to_owned(), c.muted)),
        (None, Some(p)) => out.push((format!("project {p} (this directory)"), c.muted)),
        (None, None) => {}
    }
    for t in &changes.add_tags {
        out.push((format!("+{t}"), c.green));
    }
    if let Some(Some(p)) = changes.priority {
        out.push((format!("priority {}", p.as_str()), c.priority(p)));
    }
    let now = Local::now();
    for (name, date) in [
        ("due", changes.due),
        ("wait", changes.wait),
        ("scheduled", changes.scheduled),
    ] {
        if let Some(Some(d)) = date {
            out.push((
                format!(
                    "{name} {} \u{00B7} {}",
                    dates::relative_label(d, &now),
                    local_date(d)
                ),
                if name == "due" { c.yellow } else { c.fg },
            ));
        }
    }
    out
}

impl Focusable for QuickAdd {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for QuickAdd {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(&self.theme);
        let c = TaskColors::new(&self.theme);
        let (chip_list, error) = match &self.parsed {
            Ok(changes) => (chips(changes, self.default_project.as_deref(), &c), None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let error = error.or(self.problem.map(str::to_owned));
        let title = match &self.shortcut {
            Some(s) => format!("New task ({s})"),
            None => "New task".to_owned(),
        };
        div()
            .key_context("QuickAdd")
            .capture_key_down(cx.listener(Self::capture_key))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .occlude()
            .w(px(560.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.panel)
            .text_color(p.fg)
            .shadow_lg()
            .child(div().px_1().text_sm().text_color(p.muted).child(title))
            .child(self.field.clone())
            .when(!chip_list.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap_1()
                        .text_xs()
                        .children(chip_list.into_iter().map(|(label, color)| {
                            div()
                                .px_2()
                                .rounded_md()
                                .bg(c.chip)
                                .text_color(color)
                                .child(label)
                        })),
                )
            })
            .children(error.map(|e| div().px_1().text_xs().text_color(p.error).child(e)))
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(p.muted)
                    .child("Enter adds \u{00B7} Shift+Enter adds and starts \u{00B7} Esc cancels"),
            )
    }
}

// --- Sync secret ----------------------------------------------------------------

pub enum SecretEvent {
    Save(String),
    Close,
}

/// Asks for the sync server's encryption secret, shown as dots.
pub struct SecretPrompt {
    field: Entity<TextField>,
    theme: Theme,
    _subscription: Subscription,
}

impl EventEmitter<SecretEvent> for SecretPrompt {}

impl SecretPrompt {
    pub fn new(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| {
            TextField::new("", "The secret every replica uses", field_style(&theme), cx).masked()
        });
        let subscription = cx.subscribe_in(&field, window, Self::on_field_event);
        Self {
            field,
            theme,
            _subscription: subscription,
        }
    }

    fn on_field_event(
        &mut self,
        _: &Entity<TextField>,
        event: &TextFieldEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextFieldEvent::Changed => {}
            TextFieldEvent::Submit => {
                let secret = self.field.read(cx).text().to_owned();
                if !secret.is_empty() {
                    cx.emit(SecretEvent::Save(secret));
                }
            }
            TextFieldEvent::Cancel => cx.emit(SecretEvent::Close),
        }
    }
}

impl Focusable for SecretPrompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl Render for SecretPrompt {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(&self.theme);
        div()
            .key_context("SecretPrompt")
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .occlude()
            .w(px(480.0))
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(p.border)
            .bg(p.panel)
            .text_color(p.fg)
            .shadow_lg()
            .child(
                div()
                    .px_1()
                    .text_sm()
                    .text_color(p.muted)
                    .child("Task sync secret"),
            )
            .child(self.field.clone())
            .child(div().px_1().text_xs().text_color(p.muted).child(
                "Saved in the system's credential store, not in the config. \
                 Enter saves and syncs \u{00B7} Esc cancels",
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lohtty_tasks::chrono::Duration;

    #[test]
    fn elapsed_text() {
        let t = Utc::now();
        assert_eq!(elapsed(t, t + Duration::seconds(45)), "45s");
        assert_eq!(elapsed(t, t + Duration::minutes(12)), "12m");
        assert_eq!(elapsed(t, t + Duration::minutes(65)), "1h05");
        assert_eq!(elapsed(t, t + Duration::hours(51)), "2d3h");
        assert_eq!(elapsed(t, t - Duration::minutes(1)), "0s");
    }

    #[test]
    fn sync_words() {
        let now = Utc::now();
        let ago = now - Duration::minutes(3);
        assert_eq!(sync_text(&SyncState::Off, 2, now), None);
        assert_eq!(
            sync_text(&SyncState::Synced(ago), 0, now).as_deref(),
            Some("Synced 3m ago")
        );
        assert_eq!(
            sync_text(&SyncState::Synced(ago), 2, now).as_deref(),
            Some("Synced 3m ago \u{00B7} 2 changes to send")
        );
        let failed = SyncState::Failed {
            error: "offline".to_owned(),
            at: ago,
        };
        assert_eq!(
            sync_text(&failed, 1, now).as_deref(),
            Some("Sync failed 3m ago: offline \u{00B7} 1 change to send")
        );
    }

    #[test]
    fn prefill() {
        assert_eq!(prefill_text("\n  error: boom  \nmore"), "error: boom ");
        assert_eq!(prefill_text("  \n "), "");
        assert_eq!(prefill_text(&"x".repeat(500)).len(), MAX_PREFILL + 1);
    }
}
