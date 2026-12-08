use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Link {
    pub alias: String,
    pub label: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// hostname -> SSH aliases of the other machine, tried in order
    pub peers: BTreeMap<String, Vec<Link>>,
    /// hostname -> display name
    pub names: BTreeMap<String, String>,
    pub exclude_dirs: Vec<String>,
    pub diff_max_bytes: u64,
    /// Same-size files with different mtimes are checksummed up to this size.
    pub hash_max_bytes: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            peers: BTreeMap::new(),
            names: BTreeMap::new(),
            exclude_dirs: [
                "node_modules",
                "target",
                "build",
                "install",
                "log",
                "__pycache__",
                ".venv",
                ".cache",
                ".git",
                ".mypy_cache",
                ".pytest_cache",
                ".ruff_cache",
            ]
            .map(String::from)
            .to_vec(),
            diff_max_bytes: 4 << 20,
            hash_max_bytes: 256 << 20,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        crate::util::home().join(".config/hsync/config.json")
    }

    pub fn load() -> Result<Config> {
        let p = Self::path();
        if !p.exists() {
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, serde_json::to_string_pretty(&Config::default())?)?;
        }
        let text = std::fs::read_to_string(&p)?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))
    }

    pub fn links(&self, host: &str) -> Result<&[Link]> {
        match self.peers.get(host) {
            Some(l) if !l.is_empty() => Ok(l),
            _ => bail!(
                "no peer configured for this machine ({host}).\nAdd it to {}:\n\n  \"peers\": {{ \"{host}\": [ {{ \"alias\": \"<ssh alias>\", \"label\": \"cable\" }} ] }}",
                Self::path().display()
            ),
        }
    }

    pub fn name_of(&self, host: &str) -> String {
        self.names.get(host).cloned().unwrap_or_else(|| host.to_string())
    }
}
