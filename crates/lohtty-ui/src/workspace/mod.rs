//! The window's root view: tabs, each holding a tree of split panes.

mod render;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Bounds, Context, Entity, EntityId, Focusable, IsZero, KeyBinding, Pixels,
    Subscription, Task, Window, actions,
};
use lohtty_config::{Config, ConfigWatcher, MIN_USAGE_REFRESH, TasksConfig, UsageConfig};
use lohtty_tasks::{Snapshot, SyncState, TaskItem, Uuid};
use lohtty_term::notify::Notification;
use lohtty_term::status::{Kind, Shown, State};
use lohtty_theme::Theme;
use lohtty_usage::{Poller, PollerOptions, Provider, Update};

use crate::command_palette::{Command, CommandPalette, PaletteEvent, shortcut_text};
use crate::notifier::{self, Notifier, TaskbarProgress};
use crate::pane_tree::{Axis, Direction, PaneTree, Removed, SplitId};
use crate::settings::{SettingsDialog, SettingsEvent};
use crate::task_panel::{PanelEvent, TaskPanel};
use crate::tasks::{QuickAdd, QuickAddEvent, SecretEvent, SecretPrompt};
use crate::terminal_view::{TerminalEvent, spawn_session};
use crate::usage_meter::UsageBoard;
use crate::{TerminalView, load_theme, window_background};

actions!(
    workspace,
    [
        NewTab,
        CloseTab,
        NextTab,
        PrevTab,
        SplitRight,
        SplitDown,
        ClosePane,
        FocusLeft,
        FocusRight,
        FocusUp,
        FocusDown,
        ActivateTab1,
        ActivateTab2,
        ActivateTab3,
        ActivateTab4,
        ActivateTab5,
        ActivateTab6,
        ActivateTab7,
        ActivateTab8,
        ActivateTab9,
        OpenSettings,
        TogglePaneZoom,
        OpenCommandPalette,
        AddTask,
        ToggleTaskPanel,
        StopTask,
        CompleteTask,
        UndoTaskChange,
        SyncTasks,
        SetTaskSyncSecret,
    ]
);

const KEY_CONTEXT: &str = "Workspace";
const APP_TITLE: &str = "lohtty";
/// How long a message under the title bar stays.
const NOTICE_DURATION: Duration = Duration::from_secs(8);
/// Shortest time between two desktop notifications from the same pane.
const NOTIFY_INTERVAL: Duration = Duration::from_secs(5);
/// How often the started task's timer on the title bar is redrawn.
const TASK_CLOCK: Duration = Duration::from_secs(30);

/// The commands the palette lists, in its order.
fn palette_commands(recording: bool) -> Vec<(&'static str, Box<dyn gpui::Action>)> {
    use crate::terminal_view as t;
    vec![
        ("New tab", Box::new(NewTab)),
        ("Close tab", Box::new(CloseTab)),
        ("Next tab", Box::new(NextTab)),
        ("Previous tab", Box::new(PrevTab)),
        ("Go to the last tab", Box::new(ActivateTab9)),
        ("Split right", Box::new(SplitRight)),
        ("Split down", Box::new(SplitDown)),
        ("Close pane", Box::new(ClosePane)),
        (
            "Zoom the pane (fill the tab) / show all panes",
            Box::new(TogglePaneZoom),
        ),
        ("Focus the pane on the left", Box::new(FocusLeft)),
        ("Focus the pane on the right", Box::new(FocusRight)),
        ("Focus the pane above", Box::new(FocusUp)),
        ("Focus the pane below", Box::new(FocusDown)),
        ("Copy", Box::new(t::Copy)),
        ("Paste", Box::new(t::Paste)),
        ("Search", Box::new(t::Search)),
        ("Previous prompt", Box::new(t::PreviousPrompt)),
        ("Next prompt", Box::new(t::NextPrompt)),
        (
            "Select and copy the last command's output",
            Box::new(t::SelectLastOutput),
        ),
        ("Larger text", Box::new(t::IncreaseFontSize)),
        ("Smaller text", Box::new(t::DecreaseFontSize)),
        ("Default text size", Box::new(t::ResetFontSize)),
        (
            if recording {
                "Stop recording this pane"
            } else {
                "Start recording this pane (asciinema)"
            },
            Box::new(t::ToggleRecording),
        ),
        ("Add a task", Box::new(AddTask)),
        ("Show / hide the task list", Box::new(ToggleTaskPanel)),
        ("Stop the started task", Box::new(StopTask)),
        ("Complete the started task", Box::new(CompleteTask)),
        ("Undo the last task change", Box::new(UndoTaskChange)),
        ("Sync tasks now", Box::new(SyncTasks)),
        ("Set the task sync secret", Box::new(SetTaskSyncSecret)),
        ("Settings", Box::new(OpenSettings)),
    ]
}

/// Default key bindings (close to Windows Terminal's on Windows and Linux).
pub fn key_bindings() -> Vec<KeyBinding> {
    let ctx = Some(KEY_CONTEXT);
    let mut bindings = if cfg!(target_os = "macos") {
        vec![
            KeyBinding::new("cmd-t", NewTab, ctx),
            KeyBinding::new("cmd-w", ClosePane, ctx),
            KeyBinding::new("cmd-d", SplitRight, ctx),
            KeyBinding::new("cmd-shift-d", SplitDown, ctx),
            KeyBinding::new("cmd-alt-left", FocusLeft, ctx),
            KeyBinding::new("cmd-alt-right", FocusRight, ctx),
            KeyBinding::new("cmd-alt-up", FocusUp, ctx),
            KeyBinding::new("cmd-alt-down", FocusDown, ctx),
            // iTerm2's "maximize active pane".
            KeyBinding::new("cmd-shift-enter", TogglePaneZoom, ctx),
        ]
    } else {
        vec![
            KeyBinding::new("ctrl-shift-t", NewTab, ctx),
            KeyBinding::new("ctrl-shift-w", ClosePane, ctx),
            // gpui on Windows folds Shift into the character (alt-+, alt-_);
            // the shift-= / shift-- forms cover platforms that keep it.
            KeyBinding::new("alt-shift-=", SplitRight, ctx),
            KeyBinding::new("alt-+", SplitRight, ctx),
            KeyBinding::new("alt-shift--", SplitDown, ctx),
            KeyBinding::new("alt-_", SplitDown, ctx),
            // Windows Terminal's Alt+Arrow, plus Ctrl+Alt+Arrow for setups where a
            // window manager (e.g. GlazeWM) captures Alt+Arrow globally.
            KeyBinding::new("alt-left", FocusLeft, ctx),
            KeyBinding::new("alt-right", FocusRight, ctx),
            KeyBinding::new("alt-up", FocusUp, ctx),
            KeyBinding::new("alt-down", FocusDown, ctx),
            KeyBinding::new("ctrl-alt-left", FocusLeft, ctx),
            KeyBinding::new("ctrl-alt-right", FocusRight, ctx),
            KeyBinding::new("ctrl-alt-up", FocusUp, ctx),
            KeyBinding::new("ctrl-alt-down", FocusDown, ctx),
            // WezTerm's pane zoom.
            KeyBinding::new("ctrl-shift-z", TogglePaneZoom, ctx),
        ]
    };
    bindings.extend([
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-p"
            } else {
                "ctrl-shift-p"
            },
            OpenCommandPalette,
            ctx,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-a"
            } else {
                "ctrl-shift-a"
            },
            AddTask,
            ctx,
        ),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-shift-k"
            } else {
                "ctrl-shift-k"
            },
            ToggleTaskPanel,
            ctx,
        ),
        KeyBinding::new("ctrl-tab", NextTab, ctx),
        KeyBinding::new("ctrl-shift-tab", PrevTab, ctx),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-,"
            } else {
                "ctrl-,"
            },
            OpenSettings,
            ctx,
        ),
    ]);
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl-alt"
    };
    bindings.extend([
        KeyBinding::new(&format!("{modifier}-1"), ActivateTab1, ctx),
        KeyBinding::new(&format!("{modifier}-2"), ActivateTab2, ctx),
        KeyBinding::new(&format!("{modifier}-3"), ActivateTab3, ctx),
        KeyBinding::new(&format!("{modifier}-4"), ActivateTab4, ctx),
        KeyBinding::new(&format!("{modifier}-5"), ActivateTab5, ctx),
        KeyBinding::new(&format!("{modifier}-6"), ActivateTab6, ctx),
        KeyBinding::new(&format!("{modifier}-7"), ActivateTab7, ctx),
        KeyBinding::new(&format!("{modifier}-8"), ActivateTab8, ctx),
        KeyBinding::new(&format!("{modifier}-9"), ActivateTab9, ctx),
    ]);
    bindings
}

type Pane = Entity<TerminalView>;

struct Tab {
    panes: PaneTree<Pane>,
    active: Pane,
    /// The active pane fills the tab; the others keep running, hidden.
    zoomed: bool,
}

impl Tab {
    /// Whether the active pane is shown alone (only meaningful with splits).
    fn is_zoomed(&self) -> bool {
        self.zoomed && self.has_splits()
    }

    fn has_splits(&self) -> bool {
        matches!(self.panes.root(), crate::pane_tree::Node::Split(_))
    }
}

/// A divider being dragged: the split and the index of the child before it.
#[derive(Debug, Clone, Copy)]
struct DividerDrag {
    split: SplitId,
    index: usize,
}

pub struct Workspace {
    config: Config,
    theme: Theme,
    tabs: Vec<Tab>,
    active_tab: usize,
    /// Last error (config, theme or shell start), shown in a bar until cleared.
    error: Option<String>,
    /// Where each split was last laid out, for divider dragging.
    split_bounds: Rc<RefCell<HashMap<SplitId, Bounds<Pixels>>>>,
    dragging: Option<DividerDrag>,
    /// Linux: the title bar was pressed; the window moves on the first drag.
    titlebar_pressed: bool,
    /// The open settings dialog, if any.
    settings: Option<(Entity<SettingsDialog>, Subscription)>,
    /// A message under the title bar (text, whether it is an error), and
    /// a counter so an older one's timer doesn't hide a newer one.
    notice: Option<(String, bool)>,
    notice_serial: u64,
    /// The open command palette.
    palette: Option<(Entity<CommandPalette>, Subscription)>,
    pane_subscriptions: HashMap<EntityId, Subscription>,
    /// Panes that asked for attention since they were last focused.
    attention: HashSet<EntityId>,
    /// When each pane last showed a desktop notification, to limit them.
    last_notified: HashMap<EntityId, Instant>,
    notifier: Notifier,
    /// Frame of the "working" spinner, and the timer advancing it while a
    /// pane reports work in progress.
    spinner_frame: usize,
    spinner: Option<Task<()>>,
    /// Coding agents' usage limits, shown on the title bar.
    usage: UsageBoard,
    usage_poller: Option<Poller>,
    /// Where pollers send their updates (a new poller starts when the
    /// `[usage]` settings change).
    usage_tx: async_channel::Sender<Update>,
    _usage_updates: Task<()>,
    /// Redraws the meter when the next limit window resets, so its ring
    /// drops to 0 without waiting for a poll.
    usage_reset_redraw: Option<Task<()>>,
    /// Tasks: the database's thread, and what it last read.
    task_worker: Option<lohtty_tasks::Worker>,
    task_tx: async_channel::Sender<lohtty_tasks::Update>,
    _task_updates: Task<()>,
    tasks: Option<Arc<Snapshot>>,
    /// The task just added, named in a notice once a snapshot has it.
    task_added: Option<Uuid>,
    /// The active pane's project, and the directory it was found from.
    pane_project: Option<String>,
    pane_project_dir: Option<PathBuf>,
    /// Redraws the started task's timer.
    task_clock: Option<Task<()>>,
    /// The open quick-add box.
    quick_add: Option<(Entity<QuickAdd>, Subscription)>,
    /// The task list, docked right of the panes.
    task_panel: Option<(Entity<TaskPanel>, Subscription)>,
    sync_state: SyncState,
    /// A sync was asked for: say how it went.
    sync_requested: bool,
    /// The open sync secret prompt.
    secret_prompt: Option<(Entity<SecretPrompt>, Subscription)>,
    _watcher: Option<ConfigWatcher>,
    _reload: Task<()>,
    _notification_clicks: Task<()>,
    _activation: Subscription,
}

impl Workspace {
    pub fn new(config: Config, theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<()>();
        let watcher = ConfigWatcher::spawn(move || {
            let _ = tx.try_send(());
        })
        .inspect_err(|e| tracing::warn!("config live reload disabled: {e}"))
        .ok();
        let reload = cx.spawn_in(window, async move |this, cx| {
            while rx.recv().await.is_ok() {
                // Editors emit several events per save: wait, then coalesce.
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                while rx.try_recv().is_ok() {}
                if this
                    .update_in(cx, |this, window, cx| this.reload(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        // A clicked notification brings its pane forward.
        let (notifier, clicks) = Notifier::new();
        let notification_clicks = cx.spawn_in(window, async move |this, cx| {
            while let Ok(token) = clicks.recv().await {
                let shown = this.update_in(cx, |this, window, cx| {
                    this.show_pane(token, window, cx);
                    window.activate_window();
                });
                if shown.is_err() {
                    break;
                }
            }
        });
        // Coming back to the window clears the focused pane's attention, and
        // its finished results count as seen.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active()
                && let Some(tab) = this.tabs.get(this.active_tab)
            {
                let pane = tab.active.clone();
                if this.attention.remove(&pane.entity_id()) {
                    cx.notify();
                }
                pane.update(cx, |view, cx| view.mark_seen(cx));
            }
        });

        // Usage limits, polled on a background thread.
        let (usage_tx, usage_rx) = async_channel::unbounded::<Update>();
        let usage_poller = spawn_usage_poller(&config.usage, &usage_tx);
        let usage_updates = cx.spawn(async move |this, cx| {
            while let Ok(update) = usage_rx.recv().await {
                let applied = this.update(cx, |this, cx| {
                    // A poller stopped after a settings change may still
                    // deliver a last update.
                    if usage_enabled(&this.config.usage, update.provider)
                        && this.usage.apply(update)
                    {
                        this.schedule_usage_redraw(cx);
                        cx.notify();
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        });

        // Tasks: the database is read and written on its own thread.
        let (task_tx, task_rx) = async_channel::unbounded::<lohtty_tasks::Update>();
        let task_worker = spawn_task_worker(&config.tasks, &task_tx);
        let task_updates = cx.spawn(async move |this, cx| {
            while let Ok(update) = task_rx.recv().await {
                if this
                    .update(cx, |this, cx| this.on_task_update(update, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let mut this = Self {
            config,
            theme,
            tabs: Vec::new(),
            active_tab: 0,
            error: None,
            split_bounds: Rc::default(),
            dragging: None,
            titlebar_pressed: false,
            settings: None,
            palette: None,
            notice: None,
            notice_serial: 0,
            pane_subscriptions: HashMap::new(),
            attention: HashSet::new(),
            last_notified: HashMap::new(),
            notifier,
            spinner_frame: 0,
            spinner: None,
            usage: UsageBoard::default(),
            usage_poller,
            usage_tx,
            _usage_updates: usage_updates,
            usage_reset_redraw: None,
            task_worker,
            task_tx,
            _task_updates: task_updates,
            tasks: None,
            task_added: None,
            pane_project: None,
            pane_project_dir: None,
            task_clock: None,
            quick_add: None,
            task_panel: None,
            sync_state: SyncState::Off,
            sync_requested: false,
            secret_prompt: None,
            _watcher: watcher,
            _reload: reload,
            _notification_clicks: notification_clicks,
            _activation: activation,
        };
        this.new_tab(&NewTab, window, cx);
        this
    }

    // --- Panes and tabs -------------------------------------------------------

    /// Starts a shell in a new terminal view, or records the error. It starts
    /// in the active pane's directory, so new tabs and splits open where the
    /// user is.
    fn new_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Pane> {
        let cwd = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| tab.active.read(cx).cwd());
        let spawned = match spawn_session(&self.config, cwd) {
            Ok(spawned) => spawned,
            Err(e) => {
                tracing::error!("failed to start shell: {e:#}");
                self.error = Some(format!("Failed to start the shell: {e:#}"));
                cx.notify();
                return None;
            }
        };
        let (config, theme) = (&self.config, self.theme.clone());
        let pane = cx.new(|cx| TerminalView::new(spawned, config, theme, window, cx));
        let subscription = cx.subscribe_in(&pane, window, Self::on_terminal_event);
        self.pane_subscriptions
            .insert(pane.entity_id(), subscription);
        Some(pane)
    }

    fn on_terminal_event(
        &mut self,
        pane: &Pane,
        event: &TerminalEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalEvent::TitleChanged => {
                self.update_window_title(window, cx);
                self.refresh_pane_project(false, cx);
                cx.notify();
            }
            TerminalEvent::Focused => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.panes.contains(pane)) {
                    tab.active = pane.clone();
                }
                self.attention.remove(&pane.entity_id());
                self.update_window_title(window, cx);
                self.refresh_pane_project(false, cx);
                cx.notify();
            }
            TerminalEvent::Exited => self.close_pane_entity(pane, window, cx),
            TerminalEvent::Attention(note) => {
                self.request_attention(pane, note.as_ref(), window, cx)
            }
            TerminalEvent::StatusChanged => {
                self.run_spinner(window, cx);
                cx.notify();
            }
            TerminalEvent::Recording(result) => {
                let (text, error) = match result {
                    Ok(text) => (text, false),
                    Err(text) => (text, true),
                };
                self.show_notice(text.clone(), error, cx);
            }
        }
    }

    /// A pane asked for attention. Nothing happens if the user is looking at
    /// it; otherwise its tab is marked, and when lohtty isn't in front the
    /// taskbar button flashes and a desktop notification shows the message.
    fn request_attention(
        &mut self,
        pane: &Pane,
        note: Option<&Notification>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = window.is_window_active();
        if active && pane.focus_handle(cx).is_focused(window) {
            return;
        }
        self.attention.insert(pane.entity_id());
        cx.notify();
        if active {
            return;
        }
        notifier::flash(window);
        if !self.config.notifications.desktop {
            return;
        }
        // At most one notification per pane every few seconds (bells repeat).
        let now = Instant::now();
        if self
            .last_notified
            .get(&pane.entity_id())
            .is_some_and(|at| now.duration_since(*at) < NOTIFY_INTERVAL)
        {
            return;
        }
        self.last_notified.insert(pane.entity_id(), now);
        let pane_title = pane.read(cx).title().to_owned();
        let (title, body) = match note {
            Some(note) => (
                note.title.clone().unwrap_or_else(|| pane_title.clone()),
                note.body.clone(),
            ),
            None => (pane_title, "Needs your attention".to_owned()),
        };
        self.notifier
            .notify(&title, &body, pane.entity_id().as_u64());
    }

    /// Brings the pane with this entity id forward: its tab, then the pane.
    fn show_pane(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((index, pane)) = self.tabs.iter().enumerate().find_map(|(i, tab)| {
            tab.panes
                .panes()
                .into_iter()
                .find(|p| p.entity_id().as_u64() == id)
                .map(|p| (i, p))
        }) else {
            return;
        };
        let tab = &mut self.tabs[index];
        if tab.active != pane {
            // Another pane than the zoomed one: show the splits again.
            tab.zoomed = false;
        }
        tab.active = pane;
        self.activate_tab(index, window, cx);
    }

    /// The status a tab shows: the most urgent of its panes' records.
    fn tab_status(&self, tab: &Tab, cx: &App) -> Option<Shown> {
        tab.panes
            .panes()
            .iter()
            .filter_map(|p| p.read(cx).status().into_iter().next())
            .max_by_key(|s| s.record.state.urgency())
    }

    /// The taskbar shows the most urgent status of all tabs, so work in a
    /// background tab shows while lohtty is minimized.
    fn taskbar_progress(&self, cx: &App) -> TaskbarProgress {
        let top = self
            .tabs
            .iter()
            .filter_map(|tab| self.tab_status(tab, cx))
            .max_by_key(|s| s.record.state.urgency());
        let Some(Shown { record, .. }) = top else {
            return TaskbarProgress::None;
        };
        match record.state {
            State::Working => record
                .progress
                .map_or(TaskbarProgress::Indeterminate, TaskbarProgress::Normal),
            State::Blocked => TaskbarProgress::Paused(record.progress.unwrap_or(100)),
            State::Error => TaskbarProgress::Error,
            State::Done | State::Idle => TaskbarProgress::None,
        }
    }

    fn any_working(&self, cx: &App) -> bool {
        self.tabs.iter().any(|tab| {
            tab.panes.panes().iter().any(|p| {
                p.read(cx)
                    .status()
                    .iter()
                    .any(|s| s.record.state == State::Working)
            })
        })
    }

    /// Advances the spinner ten times a second while a pane is working;
    /// the timer stops when none is.
    fn run_spinner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.spinner.is_some() || !self.any_working(cx) {
            return;
        }
        self.spinner = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let more = this.update(cx, |this, cx| {
                    if !this.any_working(cx) {
                        this.spinner = None;
                        return false;
                    }
                    this.spinner_frame = this.spinner_frame.wrapping_add(1);
                    cx.notify();
                    true
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Whether a tab has a pane waiting for the user.
    /// Whether a pane of this tab is being recorded.
    fn tab_recording(&self, tab: &Tab, cx: &App) -> bool {
        tab.panes
            .panes()
            .iter()
            .any(|p| p.read(cx).recording().is_some())
    }

    /// Shows a message under the title bar for a few seconds.
    fn show_notice(&mut self, text: String, error: bool, cx: &mut Context<Self>) {
        self.notice_serial += 1;
        let serial = self.notice_serial;
        self.notice = Some((text, error));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_DURATION).await;
            let _ = this.update(cx, |this, cx| {
                if this.notice_serial == serial {
                    this.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn tab_needs_attention(&self, tab: &Tab) -> bool {
        tab.panes
            .panes()
            .iter()
            .any(|p| self.attention.contains(&p.entity_id()))
    }

    fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.new_pane(window, cx) else {
            return;
        };
        self.tabs.push(Tab {
            panes: PaneTree::new(pane.clone()),
            active: pane,
            zoomed: false,
        });
        self.activate_tab(self.tabs.len() - 1, window, cx);
    }

    fn activate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.active_tab = index;
        self.focus_active_pane(window, cx);
    }

    fn focus_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active_tab) {
            window.focus(&tab.active.focus_handle(cx));
        }
        self.update_window_title(window, cx);
        self.refresh_pane_project(false, cx);
        cx.notify();
    }

    fn update_window_title(&self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self
            .tabs
            .get(self.active_tab)
            .map(|tab| tab.active.read(cx).title().to_owned());
        window.set_window_title(title.as_deref().unwrap_or(APP_TITLE));
    }

    fn close_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        for pane in tab.panes.panes() {
            self.pane_subscriptions.remove(&pane.entity_id());
        }
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        if self.active_tab > index || self.active_tab >= self.tabs.len() {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
        self.focus_active_pane(window, cx);
    }

    fn close_pane_entity(&mut self, pane: &Pane, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|t| t.panes.contains(pane)) else {
            return;
        };
        let tab = &mut self.tabs[index];
        // The pane that takes focus: a neighbor, else the first remaining pane.
        let successor = [
            Direction::Left,
            Direction::Up,
            Direction::Right,
            Direction::Down,
        ]
        .into_iter()
        .find_map(|d| tab.panes.neighbor(pane, d));
        match tab.panes.remove(pane) {
            Removed::LastPane => self.close_tab_at(index, window, cx),
            Removed::NotFound => {}
            Removed::Yes => {
                self.pane_subscriptions.remove(&pane.entity_id());
                self.attention.remove(&pane.entity_id());
                self.last_notified.remove(&pane.entity_id());
                if &tab.active == pane {
                    // The zoomed pane is gone: show the others again.
                    tab.zoomed = false;
                    tab.active = successor.unwrap_or_else(|| tab.panes.panes()[0].clone());
                }
                if index == self.active_tab {
                    self.focus_active_pane(window, cx);
                }
                cx.notify();
            }
        }
    }

    // --- Actions --------------------------------------------------------------

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_at(self.active_tab, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len().max(1);
        self.activate_tab((self.active_tab + 1) % n, window, cx);
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len().max(1);
        self.activate_tab((self.active_tab + n - 1) % n, window, cx);
    }

    fn split(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let Some(pane) = self.new_pane(window, cx) else {
            return;
        };
        let tab = &mut self.tabs[self.active_tab];
        let target = tab.active.clone();
        tab.panes.split(&target, axis, pane.clone());
        // The new pane must be visible.
        tab.zoomed = false;
        tab.active = pane;
        self.focus_active_pane(window, cx);
    }

    fn split_right(&mut self, _: &SplitRight, window: &mut Window, cx: &mut Context<Self>) {
        self.split(Axis::Horizontal, window, cx);
    }

    fn split_down(&mut self, _: &SplitDown, window: &mut Window, cx: &mut Context<Self>) {
        self.split(Axis::Vertical, window, cx);
    }

    fn close_pane(&mut self, _: &ClosePane, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active_tab) {
            let pane = tab.active.clone();
            self.close_pane_entity(&pane, window, cx);
        }
    }

    fn focus_direction(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if let Some(next) = tab.panes.neighbor(&tab.active, direction) {
            // Like tmux: moving to another pane leaves the zoom.
            tab.zoomed = false;
            tab.active = next;
            self.focus_active_pane(window, cx);
        }
    }

    /// Shows the active pane alone, filling the tab, or the splits again.
    /// Nothing happens in a tab with a single pane.
    fn toggle_pane_zoom(
        &mut self,
        _: &TogglePaneZoom,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if !tab.has_splits() {
            return;
        }
        tab.zoomed = !tab.zoomed;
        self.focus_active_pane(window, cx);
    }

    // --- Divider dragging -------------------------------------------------------

    fn start_drag(&mut self, split: SplitId, index: usize) {
        self.dragging = Some(DividerDrag { split, index });
    }

    fn drag_to(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.dragging else { return };
        let Some(bounds) = self.split_bounds.borrow().get(&drag.split).copied() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        if bounds.size.width.is_zero() || bounds.size.height.is_zero() {
            return;
        }
        let Some(axis) = tab.panes.axis_of(drag.split) else {
            return;
        };
        let fraction = match axis {
            Axis::Horizontal => (position.x - bounds.origin.x) / bounds.size.width,
            Axis::Vertical => (position.y - bounds.origin.y) / bounds.size.height,
        };
        tab.panes.resize(drag.split, drag.index, fraction);
        cx.notify();
    }

    // --- Command palette -----------------------------------------------------

    /// Opens the palette, or closes it when it is open.
    fn open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.take().is_some() {
            self.focus_active_pane(window, cx);
            return;
        }
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        // Shortcuts as they apply in the active pane.
        let pane = tab.active.focus_handle(cx);
        let recording = tab.active.read(cx).recording().is_some();
        let commands = palette_commands(recording)
            .into_iter()
            .map(|(label, action)| {
                let shortcut = window
                    .bindings_for_action_in(action.as_ref(), &pane)
                    .first()
                    .map(shortcut_text);
                Command {
                    label,
                    action,
                    shortcut,
                }
            })
            .collect();
        let theme = self.theme.clone();
        let palette = cx.new(|cx| CommandPalette::new(commands, theme, window, cx));
        let subscription = cx.subscribe_in(&palette, window, Self::on_palette_event);
        window.focus(&palette.focus_handle(cx));
        self.palette = Some((palette, subscription));
        cx.notify();
    }

    fn on_palette_event(
        &mut self,
        _: &Entity<CommandPalette>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette = None;
        // The action runs on the pane, as its shortcut would.
        self.focus_active_pane(window, cx);
        if let PaletteEvent::Run(action) = event {
            window.dispatch_action(action.boxed_clone(), cx);
        }
    }

    // --- Settings dialog -----------------------------------------------------

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((dialog, _)) = &self.settings {
            window.focus(&dialog.focus_handle(cx));
            return;
        }
        let (config, theme) = (self.config.clone(), self.theme.clone());
        let dialog = cx.new(|cx| SettingsDialog::new(config, theme, window, cx));
        let subscription = cx.subscribe_in(&dialog, window, Self::on_settings_event);
        window.focus(&dialog.focus_handle(cx));
        self.settings = Some((dialog, subscription));
        cx.notify();
    }

    fn on_settings_event(
        &mut self,
        _dialog: &Entity<SettingsDialog>,
        event: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings = None;
        if matches!(event, SettingsEvent::Saved) {
            // The watcher would pick the change up too; reloading now makes it
            // immediate and works even if watching is unavailable.
            self.reload(window, cx);
        }
        self.focus_active_pane(window, cx);
    }

    fn end_drag(&mut self) {
        self.dragging = None;
    }

    // --- Config reload ----------------------------------------------------------

    /// Reloads config and theme from disk. On error, keeps the current ones.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = Config::load()
            .map_err(|e| e.to_string())
            .and_then(|config| {
                let theme = load_theme(&config).map_err(|e| e.to_string())?;
                Ok((config, theme))
            });
        let (config, theme) = match result {
            Ok(loaded) => loaded,
            Err(e) => {
                tracing::error!("config not reloaded: {e}");
                self.error = Some(format!("Config error (previous settings kept): {e}"));
                cx.notify();
                return;
            }
        };

        tracing::info!(theme = %theme.name, "config reloaded");
        if config.usage != self.config.usage {
            // Stop the old poller before starting the new one.
            self.usage_poller = None;
            self.usage_poller = spawn_usage_poller(&config.usage, &self.usage_tx);
            self.usage
                .retain(|provider| usage_enabled(&config.usage, provider));
            self.schedule_usage_redraw(cx);
        }
        if config.tasks != self.config.tasks {
            self.task_worker = None;
            self.task_worker = spawn_task_worker(&config.tasks, &self.task_tx);
            self.tasks = None;
            self.task_clock = None;
            self.sync_state = SyncState::Off;
            if self.task_worker.is_none() {
                self.task_panel = None;
            }
        }
        if let Some((panel, _)) = &self.task_panel {
            panel.update(cx, |panel, cx| panel.set_theme(theme.clone(), cx));
        }
        window.set_background_appearance(window_background(&config.window));
        for pane in self.tabs.iter().flat_map(|t| t.panes.panes()) {
            pane.update(cx, |view, cx| view.apply_config(&config, theme.clone(), cx));
        }
        self.config = config;
        self.theme = theme;
        self.error = None;
        cx.notify();
    }
}

impl Workspace {
    /// Sets a timer for the meter's next reset, replacing any earlier one.
    fn schedule_usage_redraw(&mut self, cx: &mut Context<Self>) {
        let now = std::time::SystemTime::now();
        self.usage_reset_redraw = self.usage.next_reset(now).map(|at| {
            // A second late, so the window has reset when it redraws.
            let wait = at.duration_since(now).unwrap_or_default() + Duration::from_secs(1);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.schedule_usage_redraw(cx);
                    cx.notify();
                });
            })
        });
    }
}

// --- Tasks ----------------------------------------------------------------------

impl Workspace {
    fn on_task_update(&mut self, update: lohtty_tasks::Update, cx: &mut Context<Self>) {
        // A worker stopped by a settings change may still send a last update.
        if self.task_worker.is_none() {
            return;
        }
        match update {
            lohtty_tasks::Update::Snapshot(snapshot) => {
                if let Some(uuid) = self.task_added.take()
                    && let Some(task) = snapshot.tasks.iter().find(|t| t.uuid == uuid)
                {
                    let what = if task.is_active() {
                        "Added and started"
                    } else {
                        "Added"
                    };
                    let id = task.id.map(|i| format!(" {i}")).unwrap_or_default();
                    self.show_notice(format!("{what} task{id}: {}", task.description), false, cx);
                }
                if let Some((panel, _)) = &self.task_panel {
                    let snapshot = Some(snapshot.clone());
                    panel.update(cx, |panel, cx| panel.set_snapshot(snapshot, cx));
                }
                self.tasks = Some(snapshot);
                self.run_task_clock(cx);
            }
            lohtty_tasks::Update::Added(uuid) => self.task_added = Some(uuid),
            lohtty_tasks::Update::Sync(state) => self.on_sync_state(state, cx),
            lohtty_tasks::Update::Failed(e) => {
                tracing::warn!("tasks: {e}");
                self.show_notice(format!("Tasks: {e}"), true, cx);
            }
        }
        cx.notify();
    }

    fn on_sync_state(&mut self, state: SyncState, cx: &mut Context<Self>) {
        match &state {
            SyncState::Synced(_) if self.sync_requested => {
                self.sync_requested = false;
                self.show_notice("Tasks synced".to_owned(), false, cx);
            }
            // Said once, not at every retry.
            SyncState::Failed { error, .. }
                if self.sync_requested
                    || !matches!(&self.sync_state, SyncState::Failed { error: e, .. } if e == error) =>
            {
                self.sync_requested = false;
                self.show_notice(format!("Task sync failed: {error}"), true, cx);
            }
            SyncState::Off if self.sync_requested => {
                self.sync_requested = false;
                self.show_notice(
                    "Task sync isn't set up: [tasks.sync] in the config, or Taskwarrior's"
                        .to_owned(),
                    true,
                    cx,
                );
            }
            _ => {}
        }
        if let Some((panel, _)) = &self.task_panel {
            let state = state.clone();
            panel.update(cx, |panel, cx| panel.set_sync(state, cx));
        }
        self.sync_state = state;
    }

    fn sync_tasks(&mut self, _: &SyncTasks, _window: &mut Window, cx: &mut Context<Self>) {
        if self.task_worker.is_some() {
            self.sync_requested = true;
        }
        self.send_task_command(lohtty_tasks::Command::Sync, cx);
    }

    fn set_task_sync_secret(
        &mut self,
        _: &SetTaskSyncSecret,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((prompt, _)) = &self.secret_prompt {
            window.focus(&prompt.focus_handle(cx));
            return;
        }
        let theme = self.theme.clone();
        let prompt = cx.new(|cx| SecretPrompt::new(theme, window, cx));
        let subscription = cx.subscribe_in(&prompt, window, Self::on_secret_event);
        window.focus(&prompt.focus_handle(cx));
        self.secret_prompt = Some((prompt, subscription));
        cx.notify();
    }

    fn on_secret_event(
        &mut self,
        _: &Entity<SecretPrompt>,
        event: &SecretEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.secret_prompt = None;
        self.focus_active_pane(window, cx);
        let SecretEvent::Save(secret) = event else {
            return;
        };
        // The credential store may ask the user (a system dialog): not on
        // the UI thread.
        let secret = secret.clone();
        let saving = cx
            .background_executor()
            .spawn(async move { lohtty_tasks::sync::save_secret(&secret) });
        cx.spawn(async move |this, cx| {
            let result = saving.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.show_notice("Sync secret saved; syncing".to_owned(), false, cx);
                    if this.task_worker.is_some() {
                        this.sync_requested = true;
                        this.send_task_command(lohtty_tasks::Command::Sync, cx);
                    }
                }
                Err(e) => this.show_notice(format!("Can't save the sync secret: {e}"), true, cx),
            });
        })
        .detach();
    }

    /// Looks up the active pane's project when its directory changed, or
    /// always with `force` (a `.taskproject` may have been written since).
    fn refresh_pane_project(&mut self, force: bool, cx: &mut Context<Self>) {
        let dir = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| tab.active.read(cx).last_dir().map(PathBuf::from));
        if !force && dir == self.pane_project_dir {
            return;
        }
        self.pane_project = dir.as_deref().and_then(lohtty_tasks::project_for_dir);
        self.pane_project_dir = dir;
        if let Some((panel, _)) = &self.task_panel {
            let project = self.pane_project.clone();
            panel.update(cx, |panel, cx| panel.set_pane_project(project, cx));
        }
    }

    /// The started task the title bar shows.
    fn active_task(&self) -> Option<&TaskItem> {
        let snapshot = self.tasks.as_deref()?;
        crate::tasks::active_task(snapshot, self.pane_project.as_deref())
    }

    /// Redraws the title bar while a task is started, so its timer moves.
    fn run_task_clock(&mut self, cx: &mut Context<Self>) {
        let started = self
            .tasks
            .as_ref()
            .is_some_and(|s| s.tasks.iter().any(|t| t.is_active()));
        if !started {
            self.task_clock = None;
            return;
        }
        if self.task_clock.is_some() {
            return;
        }
        self.task_clock = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TASK_CLOCK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }

    fn send_task_command(&mut self, command: lohtty_tasks::Command, cx: &mut Context<Self>) {
        match &self.task_worker {
            Some(worker) => worker.send(command),
            None => self.show_notice(
                "Tasks are turned off ([tasks] enabled = false)".to_owned(),
                true,
                cx,
            ),
        }
    }

    fn add_task(&mut self, _: &AddTask, window: &mut Window, cx: &mut Context<Self>) {
        if self.task_worker.is_none() {
            self.send_task_command(lohtty_tasks::Command::Refresh, cx);
            return;
        }
        if let Some((quick_add, _)) = &self.quick_add {
            window.focus(&quick_add.focus_handle(cx));
            return;
        }
        self.palette = None;
        self.refresh_pane_project(true, cx);
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let pane = tab.active.clone();
        let selection = pane.read(cx).selection_text();
        let shortcut = window
            .bindings_for_action_in(&AddTask, &pane.focus_handle(cx))
            .first()
            .map(shortcut_text);
        let (project, theme) = (self.pane_project.clone(), self.theme.clone());
        let quick_add = cx.new(|cx| QuickAdd::new(selection, project, shortcut, theme, window, cx));
        let subscription = cx.subscribe_in(&quick_add, window, Self::on_quick_add_event);
        window.focus(&quick_add.focus_handle(cx));
        self.quick_add = Some((quick_add, subscription));
        cx.notify();
    }

    /// Opens the task list and gives it the keyboard; closes it if it has
    /// the keyboard already.
    fn toggle_task_panel(
        &mut self,
        _: &ToggleTaskPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.task_worker.is_none() {
            self.send_task_command(lohtty_tasks::Command::Refresh, cx);
            return;
        }
        if let Some((panel, _)) = &self.task_panel {
            if panel.focus_handle(cx).contains_focused(window, cx) {
                self.task_panel = None;
                self.focus_active_pane(window, cx);
            } else {
                window.focus(&panel.focus_handle(cx));
            }
            cx.notify();
            return;
        }
        self.refresh_pane_project(true, cx);
        let (snapshot, project, theme) = (
            self.tasks.clone(),
            self.pane_project.clone(),
            self.theme.clone(),
        );
        let sync = self.sync_state.clone();
        let panel = cx.new(|cx| {
            let mut panel = TaskPanel::new(snapshot, project, theme, window, cx);
            panel.set_sync(sync, cx);
            panel
        });
        let subscription = cx.subscribe_in(&panel, window, Self::on_panel_event);
        window.focus(&panel.focus_handle(cx));
        self.task_panel = Some((panel, subscription));
        cx.notify();
    }

    fn on_panel_event(
        &mut self,
        _: &Entity<TaskPanel>,
        event: &PanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PanelEvent::Command(command) => {
                let named = |uuid: &Uuid| {
                    self.tasks
                        .as_ref()
                        .and_then(|s| s.tasks.iter().find(|t| t.uuid == *uuid))
                        .map(|t| t.description.clone())
                };
                let notice = match command {
                    lohtty_tasks::Command::Done(uuid) => {
                        named(uuid).map(|d| format!("Completed: {d}"))
                    }
                    lohtty_tasks::Command::Delete(uuid) => {
                        named(uuid).map(|d| format!("Deleted: {d} (u undoes)"))
                    }
                    lohtty_tasks::Command::Undo => Some("Undid the last task change".to_owned()),
                    lohtty_tasks::Command::Sync => {
                        self.sync_requested = true;
                        None
                    }
                    _ => None,
                };
                self.send_task_command(command.clone(), cx);
                if let Some(notice) = notice {
                    self.show_notice(notice, false, cx);
                }
            }
            PanelEvent::AddTask => self.add_task(&AddTask, window, cx),
            PanelEvent::FocusTerminal => self.focus_active_pane(window, cx),
            PanelEvent::Close => {
                self.task_panel = None;
                self.focus_active_pane(window, cx);
            }
        }
    }

    fn on_quick_add_event(
        &mut self,
        _: &Entity<QuickAdd>,
        event: &QuickAddEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quick_add = None;
        self.focus_active_pane(window, cx);
        if let QuickAddEvent::Add { changes, start } = event {
            self.send_task_command(
                lohtty_tasks::Command::Add {
                    changes: changes.clone(),
                    start: *start,
                },
                cx,
            );
        }
    }

    /// Runs `make` on the started task, with a notice saying what was done.
    fn on_active_task(
        &mut self,
        verb: &str,
        make: fn(Uuid) -> lohtty_tasks::Command,
        cx: &mut Context<Self>,
    ) {
        let Some((uuid, description)) = self.active_task().map(|t| (t.uuid, t.description.clone()))
        else {
            self.show_notice("No task is started".to_owned(), true, cx);
            return;
        };
        self.send_task_command(make(uuid), cx);
        self.show_notice(format!("{verb}: {description}"), false, cx);
    }

    fn stop_task(&mut self, _: &StopTask, _window: &mut Window, cx: &mut Context<Self>) {
        self.on_active_task("Stopped", lohtty_tasks::Command::Stop, cx);
    }

    fn complete_task(&mut self, _: &CompleteTask, _window: &mut Window, cx: &mut Context<Self>) {
        self.on_active_task("Completed", lohtty_tasks::Command::Done, cx);
    }

    fn undo_task_change(
        &mut self,
        _: &UndoTaskChange,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_task_command(lohtty_tasks::Command::Undo, cx);
        if self.task_worker.is_some() {
            self.show_notice("Undid the last task change".to_owned(), false, cx);
        }
    }
}

/// The tasks thread, or none when tasks are off or no folder is known.
fn spawn_task_worker(
    tasks: &TasksConfig,
    tx: &async_channel::Sender<lohtty_tasks::Update>,
) -> Option<lohtty_tasks::Worker> {
    if !tasks.enabled {
        return None;
    }
    let Some(dir) = tasks
        .data_dir
        .clone()
        .or_else(lohtty_tasks::default_data_dir)
    else {
        tracing::warn!("tasks disabled: no folder for the task database");
        return None;
    };
    tracing::info!("tasks in {}", dir.display());
    let sync = &tasks.sync;
    let options = lohtty_tasks::WorkerOptions {
        sync: lohtty_tasks::SyncSettings {
            server: sync.server.clone().filter(|s| !s.is_empty()),
            client_id: sync.client_id.clone(),
            folder: sync.folder.clone(),
            secret: None,
        },
        use_taskrc: sync.taskrc,
        sync_interval: Duration::from_secs(sync.interval),
        ..lohtty_tasks::WorkerOptions::new(dir)
    };
    let tx = tx.clone();
    lohtty_tasks::Worker::spawn(options, move |update| {
        let _ = tx.try_send(update);
    })
    .inspect_err(|e| tracing::warn!("tasks disabled: {e}"))
    .ok()
}

fn usage_enabled(usage: &UsageConfig, provider: Provider) -> bool {
    match provider {
        Provider::Claude => usage.claude,
        Provider::Codex => usage.codex,
    }
}

/// A poller for the enabled agents, or none if the meter is off.
fn spawn_usage_poller(usage: &UsageConfig, tx: &async_channel::Sender<Update>) -> Option<Poller> {
    if !usage.claude && !usage.codex {
        return None;
    }
    let options = PollerOptions {
        claude: usage.claude,
        codex: usage.codex,
        claude_interval: Duration::from_secs(usage.refresh.max(MIN_USAGE_REFRESH)),
        ..PollerOptions::default()
    };
    let tx = tx.clone();
    Poller::spawn(options, move |update| {
        let _ = tx.try_send(update);
    })
    .inspect_err(|e| tracing::warn!("usage meter disabled: {e}"))
    .ok()
}
