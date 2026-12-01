//! The task list, docked right of the panes (Ctrl+Shift+K): projects with
//! their progress, a filter, and the tasks, driven from the keyboard.
//!
//! Keys on the list: Up/Down (or j/k) move, Enter starts or stops, d
//! completes, x deletes, e edits, a adds, u undoes, s syncs, / filters, Esc goes back
//! to the terminal.

use std::sync::Arc;

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, MouseButton, Render, ScrollHandle, Subscription, Window, div, prelude::*, px,
};
use lohtty_tasks::chrono::{Local, Utc};
use lohtty_tasks::{
    Command, Filter, ParseError, ProjectNode, Snapshot, SyncState, TaskItem, Uuid, dates,
    edit_line, parse_edit, project_tree,
};
use lohtty_theme::Theme;

use crate::settings::{Palette, field_style};
use crate::tasks::{TaskColors, elapsed, sync_text};
use crate::text_field::{TextField, TextFieldEvent};

/// Width of the panel, in pixels.
pub const PANEL_WIDTH: f32 = 400.0;
/// Tallest the project list gets before it scrolls.
const TREE_MAX_HEIGHT: f32 = 150.0;

pub enum PanelEvent {
    Command(Command),
    /// Open quick add.
    AddTask,
    /// Give the keyboard back to the terminal; the panel stays.
    FocusTerminal,
    Close,
}

/// A task being edited in place.
struct Editing {
    uuid: Uuid,
    field: Entity<TextField>,
    error: Option<String>,
    _subscription: Subscription,
}

pub struct TaskPanel {
    focus: FocusHandle,
    snapshot: Option<Arc<Snapshot>>,
    tree: Vec<ProjectNode>,
    /// The project of the active pane.
    pane_project: Option<String>,
    /// The project shown (`None`: all). Follows the pane's while `follow`.
    project: Option<String>,
    follow: bool,
    filter_field: Entity<TextField>,
    filter: Result<Filter, ParseError>,
    /// The tasks shown, in order.
    rows: Vec<Uuid>,
    /// Kept by uuid, so it stays on its task when the list changes.
    selected: Option<Uuid>,
    editing: Option<Editing>,
    sync: SyncState,
    scroll: ScrollHandle,
    theme: Theme,
    _subscription: Subscription,
}

impl EventEmitter<PanelEvent> for TaskPanel {}

impl TaskPanel {
    pub fn new(
        snapshot: Option<Arc<Snapshot>>,
        pane_project: Option<String>,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_field = cx.new(|cx| {
            TextField::new(
                "",
                "Filter: +tag pri:H due.before:eow words",
                field_style(&theme),
                cx,
            )
        });
        let subscription = cx.subscribe_in(&filter_field, window, Self::on_filter_event);
        let mut this = Self {
            focus: cx.focus_handle(),
            snapshot: None,
            tree: Vec::new(),
            project: pane_project.clone(),
            pane_project,
            follow: true,
            filter_field,
            filter: Ok(Filter::default()),
            rows: Vec::new(),
            selected: None,
            editing: None,
            sync: SyncState::Off,
            scroll: ScrollHandle::new(),
            theme,
            _subscription: subscription,
        };
        this.set_snapshot(snapshot, cx);
        this
    }

    pub fn set_snapshot(&mut self, snapshot: Option<Arc<Snapshot>>, cx: &mut Context<Self>) {
        self.tree = snapshot
            .as_deref()
            .map(|s| project_tree(&s.tasks))
            .unwrap_or_default();
        self.snapshot = snapshot;
        self.update_rows(cx);
    }

    pub fn set_pane_project(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        if self.pane_project == project {
            return;
        }
        self.pane_project = project;
        if self.follow {
            self.project = self.pane_project.clone();
            self.update_rows(cx);
        }
    }

    pub fn set_sync(&mut self, state: SyncState, cx: &mut Context<Self>) {
        self.sync = state;
        cx.notify();
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }

    fn show_project(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        self.follow = false;
        self.project = project;
        self.update_rows(cx);
    }

    fn follow_pane(&mut self, cx: &mut Context<Self>) {
        self.follow = true;
        self.project = self.pane_project.clone();
        self.update_rows(cx);
    }

    fn task(&self, uuid: Uuid) -> Option<&TaskItem> {
        self.snapshot
            .as_ref()?
            .tasks
            .iter()
            .find(|t| t.uuid == uuid)
    }

    fn update_rows(&mut self, cx: &mut Context<Self>) {
        let now = Utc::now();
        self.rows = match (&self.snapshot, &self.filter) {
            (Some(snapshot), Ok(filter)) => snapshot
                .tasks
                .iter()
                .filter(|t| self.project.as_deref().is_none_or(|p| t.in_project(p)))
                .filter(|t| filter.matches(t, now))
                .map(|t| t.uuid)
                .collect(),
            _ => Vec::new(),
        };
        // Keep the selection on its task, else on the same row.
        let index = self
            .selected
            .and_then(|u| self.rows.iter().position(|r| *r == u));
        if index.is_none() {
            self.selected = self.rows.first().copied();
        }
        cx.notify();
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        self.rows.iter().position(|r| *r == selected)
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(&uuid) = self.rows.get(index) {
            self.selected = Some(uuid);
            self.scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    fn command(&mut self, make: fn(Uuid) -> Command, cx: &mut Context<Self>) {
        if let Some(uuid) = self.selected {
            cx.emit(PanelEvent::Command(make(uuid)));
        }
    }

    fn toggle_start(&mut self, cx: &mut Context<Self>) {
        let Some(task) = self.selected.and_then(|u| self.task(u)) else {
            return;
        };
        let command = if task.is_active() {
            Command::Stop(task.uuid)
        } else {
            Command::Start(task.uuid)
        };
        cx.emit(PanelEvent::Command(command));
    }

    fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.selected.and_then(|u| self.task(u)) else {
            return;
        };
        let (uuid, line) = (task.uuid, edit_line(task, &Local));
        let field = cx.new(|cx| TextField::new(line, "", field_style(&self.theme), cx));
        let subscription = cx.subscribe_in(&field, window, Self::on_edit_event);
        window.focus(&field.focus_handle(cx));
        self.editing = Some(Editing {
            uuid,
            field,
            error: None,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn on_edit_event(
        &mut self,
        _: &Entity<TextField>,
        event: &TextFieldEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        match event {
            TextFieldEvent::Changed => {
                editing.error = None;
                cx.notify();
            }
            TextFieldEvent::Submit => {
                let line = editing.field.read(cx).text().to_owned();
                let uuid = editing.uuid;
                let Some(task) = self.task(uuid) else {
                    self.stop_edit(window, cx);
                    return;
                };
                match parse_edit(task, &line, &Local::now()) {
                    Ok(changes) => {
                        if !changes.is_empty() {
                            cx.emit(PanelEvent::Command(Command::Modify(uuid, changes)));
                        }
                        self.stop_edit(window, cx);
                    }
                    Err(e) => {
                        if let Some(editing) = &mut self.editing {
                            editing.error = Some(e.to_string());
                        }
                        cx.notify();
                    }
                }
            }
            TextFieldEvent::Cancel => self.stop_edit(window, cx),
        }
    }

    fn stop_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        window.focus(&self.focus);
        cx.notify();
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<TextField>,
        event: &TextFieldEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TextFieldEvent::Changed => {
                let text = self.filter_field.read(cx).text().to_owned();
                self.filter = Filter::parse(&text, &Local::now());
                self.update_rows(cx);
            }
            TextFieldEvent::Submit | TextFieldEvent::Cancel => window.focus(&self.focus),
        }
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Keys typed in the filter or edit field are theirs.
        if !self.focus.is_focused(window) {
            return;
        }
        let m = ev.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return;
        }
        let last = self.rows.len().saturating_sub(1);
        let index = self.selected_index();
        match ev.keystroke.key.as_str() {
            "down" | "j" => self.select(index.map_or(0, |i| (i + 1).min(last)), cx),
            "up" | "k" => self.select(index.map_or(0, |i| i.saturating_sub(1)), cx),
            "home" => self.select(0, cx),
            "end" => self.select(last, cx),
            "pagedown" => self.select(index.map_or(0, |i| (i + 10).min(last)), cx),
            "pageup" => self.select(index.map_or(0, |i| i.saturating_sub(10)), cx),
            "enter" | "space" => self.toggle_start(cx),
            "d" => self.command(Command::Done, cx),
            "x" | "delete" => self.command(Command::Delete, cx),
            "e" => self.start_edit(window, cx),
            "a" => cx.emit(PanelEvent::AddTask),
            "u" => cx.emit(PanelEvent::Command(Command::Undo)),
            "s" => cx.emit(PanelEvent::Command(Command::Sync)),
            "/" => window.focus(&self.filter_field.focus_handle(cx)),
            "escape" => cx.emit(PanelEvent::FocusTerminal),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(&self.theme);
        let c = TaskColors::new(&self.theme);
        let mut flat = Vec::new();
        fn walk<'a>(
            nodes: &'a [ProjectNode],
            depth: usize,
            out: &mut Vec<(usize, &'a ProjectNode)>,
        ) {
            for n in nodes {
                out.push((depth, n));
                walk(&n.children, depth + 1, out);
            }
        }
        walk(&self.tree, 0, &mut flat);
        let all_pending = self
            .snapshot
            .as_deref()
            .map(|s| crate::tasks::scope(s, None, Utc::now()).tasks.len())
            .unwrap_or_default();

        let row =
            |id: usize, label: String, depth: usize, pending: usize, done: usize, chosen: bool| {
                let total = pending + done;
                let ratio = if total == 0 {
                    0.0
                } else {
                    done as f32 / total as f32
                };
                div()
                    .id(("project", id))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .pl(px(8.0 + 12.0 * depth as f32))
                    .rounded_sm()
                    .when(chosen, |el| el.bg(p.accent).text_color(p.on_accent))
                    .when(!chosen, |el| el.hover(|s| s.bg(p.hover)))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        div()
                            .flex_none()
                            .text_color(if chosen { p.on_accent } else { p.muted })
                            .child(pending.to_string()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(px(40.0))
                            .h(px(4.0))
                            .rounded_full()
                            .bg(c.chip)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .w(px(40.0 * ratio))
                                    .bg(c.green),
                            ),
                    )
            };

        let all = row(
            0,
            "All projects".to_owned(),
            0,
            all_pending,
            0,
            self.project.is_none(),
        )
        .on_click(cx.listener(|this, _, _, cx| this.show_project(None, cx)));
        let nodes = flat.into_iter().enumerate().map(|(i, (depth, n))| {
            let path = n.path.clone();
            row(
                i + 1,
                n.name.clone(),
                depth,
                n.pending,
                n.completed,
                self.project.as_deref() == Some(n.path.as_str()),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.show_project(Some(path.clone()), cx)))
        });
        div()
            .id("project-tree")
            .flex()
            .flex_col()
            .max_h(px(TREE_MAX_HEIGHT))
            .overflow_y_scroll()
            .text_xs()
            .child(all)
            .children(nodes)
    }

    fn render_row(
        &self,
        index: usize,
        task: &TaskItem,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = Palette::new(&self.theme);
        let c = TaskColors::new(&self.theme);
        let now = Utc::now();
        let selected = self.selected == Some(task.uuid);
        if let Some(editing) = self.editing.as_ref().filter(|e| e.uuid == task.uuid) {
            return div()
                .flex()
                .flex_col()
                .gap_1()
                .py_1()
                .child(editing.field.clone())
                .children(
                    editing
                        .error
                        .clone()
                        .map(|e| div().text_xs().text_color(p.error).child(e)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.muted)
                        .child("Enter saves \u{00B7} Esc cancels \u{00B7} add due:mon, -tag\u{2026} at the end"),
                )
                .into_any_element();
        }
        let uuid = task.uuid;
        let muted = if selected { p.on_accent } else { p.muted };
        let due = task.due.map(|d| {
            let overdue = task.is_overdue(now);
            div()
                .flex_none()
                .text_color(if overdue && !selected { c.red } else { muted })
                .child(dates::relative_label(d, &Local::now()))
        });
        let tags = (!task.tags.is_empty()).then(|| {
            div()
                .flex_none()
                .max_w(px(90.0))
                .truncate()
                .text_color(muted)
                .child(
                    task.tags
                        .iter()
                        .map(|t| format!("+{t}"))
                        .collect::<Vec<_>>()
                        .join(" "),
                )
        });
        div()
            .id(("task", index))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py(px(2.0))
            .rounded_sm()
            .text_sm()
            .when(selected, |el| el.bg(p.accent).text_color(p.on_accent))
            .when(!selected, |el| el.hover(|s| s.bg(p.hover)))
            .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                this.selected = Some(uuid);
                window.focus(&this.focus);
                if ev.click_count() == 2 {
                    this.toggle_start(cx);
                }
                cx.notify();
            }))
            .child(
                // The box completes the task.
                div()
                    .id(("done", index))
                    .flex_none()
                    .text_color(muted)
                    .hover(|s| s.text_color(c.green))
                    .child("\u{25CB}")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        cx.emit(PanelEvent::Command(Command::Done(uuid)));
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(20.0))
                    .text_xs()
                    .text_color(muted)
                    .child(task.id.map(|i| i.to_string()).unwrap_or_default()),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(10.0))
                    .text_xs()
                    .children(task.priority.map(|pr| {
                        div()
                            .text_color(if selected {
                                p.on_accent
                            } else {
                                c.priority(pr)
                            })
                            .child(pr.as_str())
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(task.is_active() && !selected, |el| el.text_color(c.green))
                    .when(task.is_active(), |el| {
                        el.child(format!(
                            "\u{25B6} {} ",
                            task.start.map(|s| elapsed(s, now)).unwrap_or_default()
                        ))
                    })
                    .child(task.description.clone()),
            )
            .children(tags)
            .children(due)
            .into_any_element()
    }
}

impl Focusable for TaskPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TaskPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::new(&self.theme);
        let focused = self.focus.is_focused(window);
        let heading = match (&self.project, self.follow) {
            (Some(project), true) => format!("{project} \u{00B7} this directory"),
            (Some(project), false) => project.clone(),
            (None, true) => "All projects \u{00B7} this directory has none".to_owned(),
            (None, false) => "All projects".to_owned(),
        };
        let rows: Vec<gpui::AnyElement> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, uuid)| self.task(*uuid).cloned().map(|t| (i, t)))
            .map(|(i, task)| self.render_row(i, &task, cx))
            .collect();
        let empty = rows.is_empty();
        let filter_error = self.filter.as_ref().err().map(ToString::to_string);
        let loading = self.snapshot.is_none();
        let unsynced = self.snapshot.as_ref().map_or(0, |s| s.unsynced);
        let sync = sync_text(&self.sync, unsynced, Utc::now()).map(|text| {
            let failed = matches!(self.sync, SyncState::Failed { .. });
            div()
                .id("sync-tasks")
                .flex()
                .flex_row()
                .gap_1()
                .min_w_0()
                .px_1()
                .rounded_sm()
                .text_xs()
                .text_color(if failed { p.error } else { p.muted })
                .hover(|s| s.bg(p.hover))
                .child(div().flex_none().child("\u{27F3}"))
                .child(div().min_w_0().truncate().child(text))
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(PanelEvent::Command(Command::Sync));
                }))
        });

        div()
            .key_context("TaskPanel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| {
                    if this.editing.is_none() {
                        window.focus(&this.focus);
                    }
                }),
            )
            .flex()
            .flex_col()
            .flex_none()
            .w(px(PANEL_WIDTH))
            .h_full()
            .gap_2()
            .p_2()
            .border_l_1()
            .border_color(if focused { p.accent } else { p.border })
            .bg(p.panel)
            .text_color(p.fg)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_none().child("Tasks"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(p.muted)
                            .child(heading),
                    )
                    .when(!self.follow, |el| {
                        el.child(
                            div()
                                .id("follow-pane")
                                .flex_none()
                                .px_1()
                                .rounded_sm()
                                .text_xs()
                                .text_color(p.muted)
                                .hover(|s| s.bg(p.hover))
                                .child("Follow pane")
                                .on_click(cx.listener(|this, _, _, cx| this.follow_pane(cx))),
                        )
                    })
                    .child(
                        div()
                            .id("close-tasks")
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .text_color(p.muted)
                            .hover(|s| s.bg(p.hover))
                            .child("\u{2715}")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::Close))),
                    ),
            )
            .children(sync)
            .child(self.render_tree(cx))
            .child(self.filter_field.clone())
            .children(
                filter_error.map(|e| div().text_xs().text_color(p.error).child(e)),
            )
            .child(
                div()
                    .id("task-rows")
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows)
                    .when(empty, |el| {
                        el.child(div().px_2().text_sm().text_color(p.muted).child(if loading {
                            "Loading\u{2026}"
                        } else {
                            "No task here. Press a to add one."
                        }))
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child(if focused {
                        "\u{23CE} start/stop \u{00B7} d done \u{00B7} e edit \u{00B7} a add \u{00B7} x delete \u{00B7} u undo \u{00B7} s sync \u{00B7} / filter \u{00B7} Esc terminal"
                    } else {
                        "Click a task, or press the shortcut again, to use the keys"
                    }),
            )
    }
}
