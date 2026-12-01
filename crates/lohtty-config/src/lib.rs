//! User configuration (`config.toml`) and live reload.

mod save;
mod watch;

use std::path::PathBuf;

pub use watch::ConfigWatcher;

use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub shell: ShellConfig,
    pub font: FontConfig,
    pub window: WindowConfig,
    pub theme: String,
    pub scrollback: usize,
    /// Copy text to the clipboard as soon as it is selected with the mouse.
    pub copy_on_select: bool,
    pub graphics: GraphicsConfig,
    pub notifications: NotificationsConfig,
    pub usage: UsageConfig,
    pub recording: RecordingConfig,
    pub tasks: TasksConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            shell: ShellConfig::default(),
            font: FontConfig::default(),
            window: WindowConfig::default(),
            theme: "tokyo-night".into(),
            scrollback: 10_000,
            copy_on_select: false,
            graphics: GraphicsConfig::default(),
            notifications: NotificationsConfig::default(),
            usage: UsageConfig::default(),
            recording: RecordingConfig::default(),
            tasks: TasksConfig::default(),
        }
    }
}

/// Tasks (Taskwarrior-style), on the title bar and in quick add.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct TasksConfig {
    pub enabled: bool,
    /// Folder of the task database. By default Taskwarrior 3's, if it has
    /// one (`$TASKDATA`, `~/.task`), so both share tasks; else lohtty's own.
    pub data_dir: Option<PathBuf>,
    pub sync: TasksSyncConfig,
}

impl Default for TasksConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            data_dir: None,
            sync: TasksSyncConfig::default(),
        }
    }
}

/// Syncing tasks with a taskchampion-sync-server, or through a folder. The
/// server's secret isn't kept here: it goes in the OS's credential store
/// (command palette: Set the task sync secret).
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct TasksSyncConfig {
    /// A taskchampion-sync-server's URL.
    pub server: Option<String>,
    /// This replica's id on the server (a UUID); replicas of one user
    /// share it.
    pub client_id: Option<String>,
    /// A folder to sync through instead of a server.
    pub folder: Option<PathBuf>,
    /// Seconds between two syncs; 0 syncs only at start, after changes and
    /// on demand.
    pub interval: u64,
    /// Use Taskwarrior's sync settings (taskrc) when none are set here and
    /// the tasks are in Taskwarrior's own database.
    pub taskrc: bool,
}

impl Default for TasksSyncConfig {
    fn default() -> Self {
        Self {
            server: None,
            client_id: None,
            folder: None,
            interval: 300,
            taskrc: true,
        }
    }
}

/// Recording panes to asciicast files (asciinema), from the command palette.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct RecordingConfig {
    /// Folder for recordings; by default `lohtty` in the Videos folder.
    pub dir: Option<PathBuf>,
    /// asciicast version: 3 (the default), or 2 for older players.
    pub format: Option<u8>,
    /// Record what is typed too. Off by default: it would include passwords.
    pub input: bool,
    /// Longest pause kept on playback, in seconds; unset keeps every pause.
    pub idle_time_limit: Option<f64>,
}

impl RecordingConfig {
    /// Where recordings go: `dir`, else `<Videos>/lohtty`.
    pub fn folder(&self) -> Option<PathBuf> {
        self.dir
            .clone()
            .or_else(|| dirs::video_dir().map(|d| d.join("lohtty")))
            .or_else(|| dirs::home_dir().map(|h| h.join("Videos").join("lohtty")))
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Desktop notifications when a program in an unfocused window asks for
    /// attention (bell, or OSC 9 / 777 / 99). The tab mark and the taskbar
    /// flash don't depend on it.
    pub desktop: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self { desktop: true }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct UsageConfig {
    /// Claude's session and weekly limits on the title bar, read with
    /// Claude Code's sign-in (shown only when Claude Code is signed in).
    pub claude: bool,
    /// Codex's limits, from its session logs (shown only once Codex ran).
    pub codex: bool,
    /// Seconds between two requests for Claude's usage (at least 60).
    pub refresh: u64,
}

/// The shortest `usage.refresh`.
pub const MIN_USAGE_REFRESH: u64 = 60;

impl Default for UsageConfig {
    fn default() -> Self {
        Self {
            claude: true,
            codex: true,
            refresh: 120,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct GraphicsConfig {
    /// Kitty graphics protocol (images), in builds that include it. Applies
    /// to tabs and panes opened afterwards.
    pub kitty: bool,
}

impl Default for GraphicsConfig {
    fn default() -> Self {
        Self { kitty: true }
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShellConfig {
    /// `None` means the platform default (PowerShell on Windows, `$SHELL` elsewhere).
    pub program: Option<String>,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct FontConfig {
    pub family: String,
    pub size: f32,
    pub ligatures: bool,
    /// Fonts tried, in order, for characters the main font lacks (e.g. Nerd
    /// Font icons). `None` picks installed fonts from [`DEFAULT_FALLBACKS`];
    /// the system fallback (emoji, CJK...) always applies afterwards.
    pub fallbacks: Option<Vec<String>>,
}

/// Fallback candidates used when `font.fallbacks` isn't set: common fonts
/// carrying Nerd Font icons (used by prompts such as oh-my-posh or starship).
pub const DEFAULT_FALLBACKS: &[&str] = &[
    "Symbols Nerd Font Mono",
    "Symbols Nerd Font",
    "CaskaydiaCove Nerd Font Mono",
    "CaskaydiaMono Nerd Font Mono",
    "FiraCode Nerd Font Mono",
    "JetBrainsMono Nerd Font Mono",
    "MesloLGS Nerd Font Mono",
    "Hack Nerd Font Mono",
];

/// The generic family name: the default on Linux, where it stands for the
/// first installed of [`MONOSPACE_CANDIDATES`].
pub const MONOSPACE: &str = "monospace";

/// Fonts tried, in order, for the generic [`MONOSPACE`] family: the usual
/// monospace fonts of Linux distributions first.
pub const MONOSPACE_CANDIDATES: &[&str] = &[
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Liberation Mono",
    "Ubuntu Mono",
    "Cascadia Mono",
    "Source Code Pro",
    "Hack",
    "Menlo",
    "Consolas",
];

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            // Cascadia Code ships with Windows Terminal and has ligatures;
            // Menlo ships with macOS.
            family: if cfg!(windows) {
                "Cascadia Code"
            } else if cfg!(target_os = "macos") {
                "Menlo"
            } else {
                MONOSPACE
            }
            .into(),
            size: 14.0,
            ligatures: true,
            fallbacks: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct WindowConfig {
    /// 0.0 (fully transparent) to 1.0 (opaque).
    pub opacity: f32,
    pub blur: bool,
    pub padding: f32,
    pub width: f32,
    pub height: f32,
    /// Fade the text of panes that don't have the focus.
    pub dim_unfocused: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            blur: false,
            padding: 8.0,
            width: 1000.0,
            height: 650.0,
            dim_unfocused: true,
        }
    }
}

/// `%APPDATA%\lohtty` on Windows, `$XDG_CONFIG_HOME/lohtty` elsewhere.
pub fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lohtty"))
}

/// User themes: `<config dir>/themes/<name>.toml`.
pub fn themes_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("themes"))
}

/// Environment variable naming another config file to use (portable setups,
/// tests). Themes still come from the config directory.
pub const CONFIG_ENV: &str = "LOHTTY_CONFIG";

impl Config {
    /// `$LOHTTY_CONFIG` if set, else `<config dir>/config.toml`.
    pub fn default_path() -> Option<PathBuf> {
        match std::env::var_os(CONFIG_ENV).filter(|p| !p.is_empty()) {
            Some(path) => Some(PathBuf::from(path)),
            None => config_dir().map(|d| d.join("config.toml")),
        }
    }

    pub fn parse(src: &str, path: PathBuf) -> Result<Self, ConfigError> {
        toml::from_str(src).map_err(|source| ConfigError::Parse { path, source })
    }

    /// Loads the config from the default path. A missing file yields the defaults.
    pub fn load() -> Result<Self, ConfigError> {
        let Some(path) = Self::default_path() else {
            return Ok(Self::default());
        };
        match std::fs::read_to_string(&path) {
            Ok(src) => Self::parse(&src, path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::debug!(?path, "no config file, using defaults");
                Ok(Self::default())
            }
            Err(source) => Err(ConfigError::Io { path, source }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(Config::parse("", "x".into()).unwrap(), Config::default());
    }

    #[test]
    fn tasks_section() {
        let cfg = Config::parse(
            "[tasks]
enabled = false
data_dir = \"D:/tasks\"

[tasks.sync]
server = \"https://tw.example.org\"
client_id = \"5c4f2a7e-8a1b-4c3d-9e0f-112233445566\"
interval = 0
",
            "x".into(),
        )
        .unwrap();
        assert!(!cfg.tasks.enabled);
        assert_eq!(cfg.tasks.data_dir, Some(PathBuf::from("D:/tasks")));
        assert_eq!(
            cfg.tasks.sync.server.as_deref(),
            Some("https://tw.example.org")
        );
        assert_eq!(cfg.tasks.sync.interval, 0);
        assert!(cfg.tasks.sync.taskrc);
        assert!(Config::default().tasks.enabled);
    }

    #[test]
    fn recording_section() {
        let cfg = Config::parse(
            "[recording]
dir = \"D:/casts\"
format = 2
input = true
idle_time_limit = 1.5
",
            "x".into(),
        )
        .unwrap();
        assert_eq!(cfg.recording.folder(), Some(PathBuf::from("D:/casts")));
        assert_eq!(cfg.recording.format, Some(2));
        assert!(cfg.recording.input);
        assert_eq!(cfg.recording.idle_time_limit, Some(1.5));
        let default = RecordingConfig::default();
        assert!(!default.input);
        assert!(default.folder().is_some_and(|d| d.ends_with("lohtty")));
    }

    #[test]
    fn font_fallbacks_default_to_auto() {
        assert_eq!(Config::default().font.fallbacks, None);
        let cfg = Config::parse(
            "[font]\nfallbacks = [\"Symbols Nerd Font Mono\"]\n",
            "x".into(),
        )
        .unwrap();
        assert_eq!(
            cfg.font.fallbacks.as_deref(),
            Some(&["Symbols Nerd Font Mono".to_string()][..])
        );
    }

    #[test]
    fn usage_section() {
        assert_eq!(Config::default().usage, UsageConfig::default());
        let cfg = Config::parse(
            "[usage]
codex = false
refresh = 300
",
            "x".into(),
        )
        .unwrap();
        assert!(cfg.usage.claude);
        assert!(!cfg.usage.codex);
        assert_eq!(cfg.usage.refresh, 300);
    }

    #[test]
    fn partial_override() {
        let cfg =
            Config::parse("theme = \"other\"\n[window]\nopacity = 0.8\n", "x".into()).unwrap();
        assert_eq!(cfg.theme, "other");
        assert_eq!(cfg.window.opacity, 0.8);
        assert_eq!(cfg.window.padding, WindowConfig::default().padding);
    }
}
