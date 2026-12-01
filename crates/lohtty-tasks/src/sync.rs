//! Where tasks sync to, and the secret that encrypts them.
//!
//! Settings come from lohtty's config, else from Taskwarrior's `taskrc`
//! (`sync.server.url`, `sync.server.client_id`, `sync.encryption_secret`,
//! `sync.local.server_dir`), so a machine already syncing with Taskwarrior
//! syncs here too. Taskwarrior's settings apply only when lohtty works on
//! Taskwarrior's own database: a database of lohtty's own never joins
//! Taskwarrior's server unless lohtty's config says so. The secret is looked up in `$LOHTTY_TASKS_SYNC_SECRET`,
//! then the OS's credential store (Keychain, Credential Manager, Secret
//! Service), then `taskrc`.

use std::path::{Path, PathBuf};
use std::sync::Once;

use taskchampion::chrono::{DateTime, Utc};
use taskchampion::{ServerConfig, Uuid};

/// The variable that can hold the sync secret.
pub const SECRET_ENV: &str = "LOHTTY_TASKS_SYNC_SECRET";
/// Where the secret is kept in the OS's credential store.
const KEYRING_SERVICE: &str = "lohtty";
const KEYRING_USER: &str = "tasks-sync-secret";

/// Sync settings, as written in a config file. Empty fields are unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncSettings {
    /// A taskchampion-sync-server's URL.
    pub server: Option<String>,
    pub client_id: Option<String>,
    /// A folder to sync through instead of a server.
    pub folder: Option<PathBuf>,
    /// Only from `taskrc`; lohtty's config doesn't hold secrets.
    pub secret: Option<String>,
}

impl SyncSettings {
    pub fn is_empty(&self) -> bool {
        self.server.is_none() && self.folder.is_none()
    }
}

/// Where to sync, once settled.
#[derive(Clone, PartialEq, Eq)]
pub enum SyncTarget {
    Server {
        url: String,
        client_id: Uuid,
        secret: String,
    },
    Folder(PathBuf),
}

impl std::fmt::Debug for SyncTarget {
    /// Without the secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncTarget::Server { url, client_id, .. } => {
                write!(f, "Server({url}, client {client_id})")
            }
            SyncTarget::Folder(dir) => write!(f, "Folder({})", dir.display()),
        }
    }
}

impl SyncTarget {
    pub(crate) fn server_config(&self) -> ServerConfig {
        match self {
            SyncTarget::Server {
                url,
                client_id,
                secret,
            } => ServerConfig::Remote {
                url: url.clone(),
                client_id: *client_id,
                encryption_secret: secret.as_bytes().to_vec(),
            },
            SyncTarget::Folder(dir) => ServerConfig::Local {
                server_dir: dir.clone(),
            },
        }
    }
}

/// How syncing is going, for the title bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncState {
    /// No sync configured.
    Off,
    Syncing,
    Synced(DateTime<Utc>),
    Failed {
        error: String,
        at: DateTime<Utc>,
    },
}

/// Settles the target: lohtty's settings win; Taskwarrior's are used when
/// lohtty's name neither a server nor a folder. `Ok(None)`: no sync.
pub fn resolve(lohtty: &SyncSettings, taskrc: &SyncSettings) -> Result<Option<SyncTarget>, String> {
    let s = if lohtty.is_empty() { taskrc } else { lohtty };
    if let Some(url) = &s.server {
        let id = s
            .client_id
            .as_deref()
            .ok_or("sync needs a client_id (a UUID) with the server")?;
        let client_id =
            Uuid::parse_str(id.trim()).map_err(|_| format!("client_id {id:?} isn't a UUID"))?;
        let secret = std::env::var(SECRET_ENV)
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| match load_secret() {
                Ok(secret) => secret,
                Err(e) => {
                    tracing::warn!("can't read the sync secret from the credential store: {e}");
                    None
                }
            })
            .or_else(|| s.secret.clone().or_else(|| taskrc.secret.clone()))
            .ok_or("no sync secret: set it from the command palette (Set the task sync secret)")?;
        return Ok(Some(SyncTarget::Server {
            url: url.clone(),
            client_id,
            secret,
        }));
    }
    Ok(s.folder.clone().map(SyncTarget::Folder))
}

/// Taskwarrior's config file: `$TASKRC`, `~/.taskrc`, else
/// `<config dir>/task/taskrc`.
pub fn taskrc_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TASKRC") {
        return Some(p.into());
    }
    let home = dirs::home_dir().map(|h| h.join(".taskrc"));
    let xdg = dirs::config_dir().map(|d| d.join("task").join("taskrc"));
    [home, xdg].into_iter().flatten().find(|p| p.is_file())
}

/// What lohtty reads from a `taskrc`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Taskrc {
    pub sync: SyncSettings,
    /// `data.location`: where Taskwarrior keeps its database.
    pub data_location: Option<PathBuf>,
}

impl Taskrc {
    /// Taskwarrior's database folder: `$TASKDATA` (passed in), else
    /// `data.location`, else `~/.task`.
    pub fn data_dir(&self, taskdata: Option<PathBuf>) -> Option<PathBuf> {
        taskdata
            .or_else(|| self.data_location.clone())
            .or_else(|| dirs::home_dir().map(|h| h.join(".task")))
    }

    /// The sync settings for a database in `dir`: Taskwarrior's when `dir`
    /// is Taskwarrior's database, else none.
    pub fn sync_for(&self, dir: &Path, taskdata: Option<PathBuf>) -> SyncSettings {
        match self.data_dir(taskdata) {
            Some(tw) if same_dir(dir, &tw) => self.sync.clone(),
            _ => SyncSettings::default(),
        }
    }
}

/// Whether two paths name the same folder (through symlinks too).
fn same_dir(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_owned());
    real(a) == real(b)
}

/// The `taskrc` found by [`taskrc_path`] (none: empty).
pub fn load_taskrc() -> Taskrc {
    taskrc_path().map(|p| read_taskrc(&p)).unwrap_or_default()
}

/// What a `taskrc` says (missing or unreadable: nothing).
pub fn read_taskrc(path: &Path) -> Taskrc {
    std::fs::read_to_string(path)
        .map(|text| parse_taskrc(&text))
        .unwrap_or_default()
}

fn parse_taskrc(text: &str) -> Taskrc {
    let mut rc = Taskrc::default();
    let s = &mut rc.sync;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        let value = (!value.is_empty()).then(|| value.to_owned());
        match key.trim() {
            // `origin` was the name before Taskwarrior 3.1.
            "sync.server.url" | "sync.server.origin" => s.server = value,
            "sync.server.client_id" => s.client_id = value,
            "sync.encryption_secret" => s.secret = value,
            "sync.local.server_dir" => s.folder = value.map(|v| expand_home(&v)),
            "data.location" => rc.data_location = value.map(|v| expand_home(&v)),
            _ => {}
        }
    }
    rc
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

fn keyring_entry() -> Result<keyring_core::Entry, String> {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new()
            .map(|s| s as std::sync::Arc<keyring_core::CredentialStore>);
        #[cfg(windows)]
        let store = windows_native_keyring_store::Store::new()
            .map(|s| s as std::sync::Arc<keyring_core::CredentialStore>);
        #[cfg(all(unix, not(target_os = "macos")))]
        let store = zbus_secret_service_keyring_store::Store::new()
            .map(|s| s as std::sync::Arc<keyring_core::CredentialStore>);
        match store {
            Ok(store) => keyring_core::set_default_store(store),
            Err(e) => tracing::warn!("no credential store: {e}"),
        }
    });
    keyring_core::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|e| e.to_string())
}

/// The secret saved in the OS's credential store, if any.
pub fn load_secret() -> Result<Option<String>, String> {
    match keyring_entry()?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Saves the secret in the OS's credential store.
pub fn save_secret(secret: &str) -> Result<(), String> {
    keyring_entry()?
        .set_password(secret)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "5c4f2a7e-8a1b-4c3d-9e0f-112233445566";

    #[test]
    fn taskrc() {
        let rc = parse_taskrc(
            "# comment\n\
             sync.server.url = https://tw.example.org  # trailing\n\
             sync.server.client_id=5c4f2a7e-8a1b-4c3d-9e0f-112233445566\n\
             sync.encryption_secret=s3cret\n\
             include light-256.theme\n\
             data.location=~/tasks\n",
        );
        let s = &rc.sync;
        assert_eq!(s.server.as_deref(), Some("https://tw.example.org"));
        assert_eq!(s.client_id.as_deref(), Some(ID));
        assert_eq!(s.secret.as_deref(), Some("s3cret"));
        assert_eq!(s.folder, None);
        let home = dirs::home_dir().unwrap();
        assert_eq!(rc.data_location, Some(home.join("tasks")));
        let old = parse_taskrc("sync.server.origin=http://old");
        assert_eq!(old.sync.server.as_deref(), Some("http://old"));
        assert_eq!(
            parse_taskrc("sync.local.server_dir=~/sync").sync.folder,
            Some(home.join("sync"))
        );
    }

    #[test]
    fn taskwarrior_data_dir() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(Taskrc::default().data_dir(None), Some(home.join(".task")));
        let rc = Taskrc {
            data_location: Some("/tw".into()),
            ..Taskrc::default()
        };
        assert_eq!(rc.data_dir(None), Some("/tw".into()));
        assert_eq!(rc.data_dir(Some("/env".into())), Some("/env".into()));
    }

    #[test]
    fn taskrc_sync_only_for_taskwarriors_database() {
        let tw = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let rc = Taskrc {
            sync: SyncSettings {
                folder: Some("/server".into()),
                ..SyncSettings::default()
            },
            data_location: Some(tw.path().to_owned()),
        };
        assert_eq!(rc.sync_for(tw.path(), None), rc.sync);
        assert!(rc.sync_for(other.path(), None).is_empty());
        // $TASKDATA moves Taskwarrior's database.
        let env = Some(other.path().to_owned());
        assert_eq!(rc.sync_for(other.path(), env.clone()), rc.sync);
        assert!(rc.sync_for(tw.path(), env).is_empty());
        // The same folder through a symlink.
        #[cfg(unix)]
        {
            let link = other.path().join("link");
            std::os::unix::fs::symlink(tw.path(), &link).unwrap();
            assert_eq!(rc.sync_for(&link, None), rc.sync);
        }
    }

    #[test]
    fn lohtty_settings_win() {
        let taskrc = SyncSettings {
            server: Some("https://tw".to_owned()),
            client_id: Some(ID.to_owned()),
            secret: Some("from-taskrc".to_owned()),
            folder: None,
        };
        let folder = SyncSettings {
            folder: Some("/sync".into()),
            ..SyncSettings::default()
        };
        assert_eq!(
            resolve(&folder, &taskrc),
            Ok(Some(SyncTarget::Folder("/sync".into())))
        );
        assert_eq!(
            resolve(&SyncSettings::default(), &SyncSettings::default()),
            Ok(None)
        );
    }

    #[test]
    fn server_needs_a_uuid() {
        let bad = SyncSettings {
            server: Some("https://tw".to_owned()),
            client_id: Some("me".to_owned()),
            ..SyncSettings::default()
        };
        assert!(
            resolve(&bad, &SyncSettings::default())
                .unwrap_err()
                .contains("UUID")
        );
        let missing = SyncSettings {
            client_id: None,
            ..bad
        };
        assert!(
            resolve(&missing, &SyncSettings::default())
                .unwrap_err()
                .contains("client_id")
        );
    }

    #[test]
    fn debug_hides_the_secret() {
        let t = SyncTarget::Server {
            url: "https://tw".to_owned(),
            client_id: Uuid::parse_str(ID).unwrap(),
            secret: "s3cret".to_owned(),
        };
        assert!(!format!("{t:?}").contains("s3cret"));
    }
}
