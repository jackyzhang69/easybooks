//! Common doctor section for plugin `doctor --json` output.

use crate::home::{self, Home};
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct CommonDoctor {
    pub plugin_id: &'static str,
    pub version: &'static str,
}

impl CommonDoctor {
    pub fn new(plugin_id: &'static str, version: &'static str) -> Self {
        Self { plugin_id, version }
    }

    pub fn section(&self) -> Result<Value, String> {
        let home = Home::resolve().map_err(|error| error.to_string())?;
        let configured = home::read_durable_token()
            .map_err(|error| error.to_string())?
            .is_some();
        let install_home = home.plugin_install_root(self.plugin_id).join("current");
        Ok(json!({
            "credential": {
                "connected": if configured { "connected" } else { "not_connected" },
                "token_slot": "user.json",
            },
            "install_home": {
                "path": install_home,
                "present": install_home.join("runtime-manifest.json").is_file(),
            },
            "plugin_id": self.plugin_id,
            "version": self.version,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn install_home_checks_current_runtime_manifest() {
        let _guard = crate::test_env::lock();
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var_os(home::PLATFORM_HOME_ENV);
        std::env::set_var(home::PLATFORM_HOME_ENV, tmp.path());

        let section = CommonDoctor::new("anymatch", "0.1.0").section().unwrap();
        let current = tmp.path().join("plugins/anymatch/current");
        assert_eq!(section["install_home"]["path"], current.display().to_string());
        assert_eq!(section["install_home"]["present"], false);

        fs::create_dir_all(&current).unwrap();
        fs::write(current.join("runtime-manifest.json"), "{}").unwrap();
        let section = CommonDoctor::new("anymatch", "0.1.0").section().unwrap();
        assert_eq!(section["install_home"]["path"], current.display().to_string());
        assert_eq!(section["install_home"]["present"], true);

        match prev {
            Some(value) => std::env::set_var(home::PLATFORM_HOME_ENV, value),
            None => std::env::remove_var(home::PLATFORM_HOME_ENV),
        }
    }
}
