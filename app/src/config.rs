//! Saved rules, kept in %APPDATA%\SplitWire7\config.json.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub args: String,
    pub adapter_guid: String,
    /// Driver description, used to find the adapter again when Windows gives
    /// it a new id (a phone plugged into another USB port, for example).
    #[serde(default)]
    pub adapter_description: String,
    /// Services and helpers that belong to the app but live outside its
    /// folder (an updater, a background service). Routed with it.
    #[serde(default)]
    pub extras: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Config {
    /// Fail connections when the adapter is gone instead of using another one.
    #[serde(default = "default_true")]
    pub strict: bool,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Master switch. Off: every app uses the Windows default connection.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// The "still running in the tray" notice was shown once already.
    #[serde(default)]
    pub tray_hint_shown: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Config { strict: true, enabled: true, rules: Vec::new(), tray_hint_shown: false }
    }
}

fn path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("SplitWire7").join("config.json"))
}

impl Config {
    pub fn load() -> Config {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = path().ok_or("APPDATA is not set")?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
    }

    pub fn rule(&self, id: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| r.id == id)
    }
}

pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}{:x}", t & 0xffff_ffff_ffff, N.fetch_add(1, Ordering::Relaxed))
}
