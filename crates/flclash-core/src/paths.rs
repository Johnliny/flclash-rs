//! Filesystem layout for FlClash RS.
//!
//! FlClash RS keeps its own data in `~/.local/share/flclash-rs` (and friends)
//! and only *reads* the original FlClash data directory
//! (`~/.local/share/com.follow.clash`) when importing.

use std::path::{Path, PathBuf};

const APP_DIR: &str = "flclash-rs";
const FLCLASH_DIR: &str = "com.follow.clash";

#[derive(Clone, Debug)]
pub struct Paths {
    /// `~/.local/share/flclash-rs`
    pub data_dir: PathBuf,
    /// `~/.config/flclash-rs`
    pub config_dir: PathBuf,
    /// `~/.cache/flclash-rs`
    pub cache_dir: PathBuf,
    /// `<data_dir>/profiles`
    pub profiles_dir: PathBuf,
    /// `<data_dir>/core` — the Concord core home (GEO data, rule-set cache, ...)
    pub home_dir: PathBuf,
    /// Unix socket the core dials (host listens on it).
    pub socket_path: PathBuf,
    /// `<data_dir>/flclash.sqlite`
    pub database_path: PathBuf,
    /// `<home_dir>/config.yaml` — merged configuration handed to the core.
    pub config_path: PathBuf,
    pub geoip_path: PathBuf,
    pub geosite_path: PathBuf,
    /// `<data_dir>/core.log`
    pub log_path: PathBuf,
    /// Original FlClash data directory (read-only source for the importer).
    pub flclash_data_dir: Option<PathBuf>,
    /// Bundled static assets (`assets/` in the repository / install prefix).
    pub assets_dir: Option<PathBuf>,
    /// Directory holding the `concord` core binary.
    pub core_bin: Option<PathBuf>,
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> PathBuf {
    env_dir("HOME").unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg_data_home() -> PathBuf {
    env_dir("XDG_DATA_HOME").unwrap_or_else(|| home_dir().join(".local/share"))
}

fn xdg_config_home() -> PathBuf {
    env_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home_dir().join(".config"))
}

fn xdg_cache_home() -> PathBuf {
    env_dir("XDG_CACHE_HOME").unwrap_or_else(|| home_dir().join(".cache"))
}

fn xdg_runtime_dir() -> Option<PathBuf> {
    env_dir("XDG_RUNTIME_DIR")
}

/// Locate the bundled assets directory.
pub fn discover_assets() -> Option<PathBuf> {
    if let Some(dir) = env_dir("FLCLASH_RS_ASSETS") {
        if dir.join("data").is_dir() || dir.join("images").is_dir() {
            return Some(dir);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        // Resolve symlinks so installed launchers work.
        let exe = exe.canonicalize().unwrap_or(exe);
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("assets"));
            candidates.push(dir.join("../share/flclash-rs"));
            candidates.push(dir.join("../../assets"));
            candidates.push(dir.join("../../../assets"));
        }
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets"));
    candidates
        .into_iter()
        .find(|dir| dir.join("data").is_dir() || dir.join("images").is_dir())
        .map(|dir| dir.canonicalize().unwrap_or(dir))
}

/// Locate the Concord core binary. Order: `FLCLASH_RS_CORE` env, bundled next
/// to the executable / assets, then the FlClash checkout next to this repo.
pub fn discover_core_bin() -> Option<PathBuf> {
    if let Some(bin) = env_dir("FLCLASH_RS_CORE") {
        if bin.is_file() {
            return Some(bin);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let exe = exe.canonicalize().unwrap_or(exe);
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("concord"));
            candidates.push(dir.join("../lib/flclash-rs/concord"));
        }
    }
    // Dev checkouts: flclash-rs/ next to FlClash/.
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."));
    candidates.push(repo_root.join("FlClash/concord/target/release/concord"));
    candidates.push(repo_root.join("FlClash/concord/target/debug/concord"));
    candidates.push(repo_root.join("concord/target/release/concord"));
    candidates.push(repo_root.join("concord/target/debug/concord"));
    candidates.into_iter().find(|p| p.is_file())
}

impl Paths {
    /// Build the default layout for the current user.
    pub fn discover() -> Self {
        let data_dir =
            env_dir("FLCLASH_RS_DATA_DIR").unwrap_or_else(|| xdg_data_home().join(APP_DIR));
        let config_dir = xdg_config_home().join(APP_DIR);
        let cache_dir = xdg_cache_home().join(APP_DIR);
        let profiles_dir = data_dir.join("profiles");
        let home_dir = data_dir.join("core");
        // Keep the socket path short: unix socket paths are limited to ~107 bytes.
        let socket_path = match xdg_runtime_dir() {
            Some(dir) => dir.join("flclash-rs-core.sock"),
            None => data_dir.join("core.sock"),
        };
        let database_path = data_dir.join("flclash.sqlite");
        let config_path = home_dir.join("config.yaml");
        let geoip_path = home_dir.join("GEOIP.metadb");
        let geosite_path = home_dir.join("GEOSITE.dat");
        let log_path = data_dir.join("core.log");
        let flclash_data_dir = {
            let dir = xdg_data_home().join(FLCLASH_DIR);
            dir.is_dir().then_some(dir)
        };
        Self {
            data_dir,
            config_dir,
            cache_dir,
            profiles_dir,
            home_dir,
            socket_path,
            database_path,
            config_path,
            geoip_path,
            geosite_path,
            log_path,
            flclash_data_dir,
            assets_dir: discover_assets(),
            core_bin: discover_core_bin(),
        }
    }

    /// Override the data directory (used by tests and the automation modes).
    pub fn with_data_dir(mut self, data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        self.data_dir = data_dir.clone();
        self.profiles_dir = data_dir.join("profiles");
        self.home_dir = data_dir.join("core");
        self.database_path = data_dir.join("flclash.sqlite");
        self.config_path = self.home_dir.join("config.yaml");
        self.geoip_path = self.home_dir.join("GEOIP.metadb");
        self.geosite_path = self.home_dir.join("GEOSITE.dat");
        self.log_path = data_dir.join("core.log");
        self.socket_path = match xdg_runtime_dir() {
            Some(dir) => dir.join(format!("flclash-rs-core-{}.sock", std::process::id())),
            None => data_dir.join("core.sock"),
        };
        self
    }

    /// Create all managed directories.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(&self.config_dir)?;
        std::fs::create_dir_all(&self.cache_dir)?;
        std::fs::create_dir_all(&self.profiles_dir)?;
        std::fs::create_dir_all(&self.home_dir)?;
        Ok(())
    }

    /// Copy the bundled GEO databases into the core home when missing.
    /// Returns `true` when both files are available afterwards.
    pub fn ensure_geo(&self) -> bool {
        let sources: Vec<PathBuf> = self
            .assets_dir
            .iter()
            .map(|a| a.join("data"))
            .chain(self.flclash_data_dir.iter().cloned())
            .collect();
        for (dest, name) in [
            (&self.geoip_path, "GEOIP.metadb"),
            (&self.geosite_path, "GEOSITE.dat"),
        ] {
            if dest.is_file() {
                continue;
            }
            for src in &sources {
                let candidate = src.join(name);
                if candidate.is_file() {
                    if let Some(parent) = dest.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if std::fs::copy(&candidate, dest).is_ok() {
                        break;
                    }
                }
            }
        }
        self.geoip_path.is_file() && self.geosite_path.is_file()
    }

    pub fn profile_file(&self, id: i64) -> PathBuf {
        self.profiles_dir.join(format!("{id}.yaml"))
    }

    pub fn icon_png(&self) -> Option<PathBuf> {
        self.assets_dir
            .as_ref()
            .map(|a| a.join("images/icon.png"))
            .filter(|p| p.is_file())
    }

    pub fn mono_font(&self) -> Option<PathBuf> {
        self.assets_dir
            .as_ref()
            .map(|a| a.join("fonts/JetBrainsMono-Regular.ttf"))
            .filter(|p| p.is_file())
    }

    pub fn flclash_db(&self) -> Option<PathBuf> {
        let dir = self.flclash_data_dir.as_ref()?;
        let db = dir.join("database.sqlite");
        db.is_file().then_some(db)
    }

    pub fn flclash_prefs(&self) -> Option<PathBuf> {
        let dir = self.flclash_data_dir.as_ref()?;
        let prefs = dir.join("shared_preferences.json");
        prefs.is_file().then_some(prefs)
    }
}
