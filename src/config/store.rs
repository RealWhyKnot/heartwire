use std::path::{Path, PathBuf};

use super::Config;

pub(crate) fn data_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base =
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.unwrap_or_else(std::env::temp_dir).join("heartwire")
}

fn hr_osc_config(base: &Path) -> Option<PathBuf> {
    let path = base
        .parent()?
        .join("me.kamyu.hr-osc")
        .join("data")
        .join("config.json");
    path.is_file().then_some(path)
}

pub(crate) struct Loaded {
    pub config: Config,
    pub hr_osc: Option<PathBuf>,
}

pub(crate) fn read_hr_osc(path: &Path) -> Option<Config> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| Config::from_json(&text))
}

pub(crate) struct Store {
    path: PathBuf,
}

impl Store {
    pub(crate) fn new(dir: &Path) -> Store {
        Store {
            path: dir.join("config.json"),
        }
    }

    pub(crate) fn load(&self) -> Loaded {
        let mut last_error = None;
        for _ in 0..5 {
            match std::fs::read_to_string(&self.path) {
                Ok(text) => {
                    return Loaded {
                        config: Config::from_json(&text),
                        hr_osc: None,
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let config = Config::default();
                    self.save(&config);
                    return Loaded {
                        config,
                        hr_osc: hr_osc_config(self.path.parent().unwrap_or(Path::new("."))),
                    };
                }
                Err(error) => {
                    last_error = Some(error);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }
        if let Some(error) = last_error {
            tracing::warn!(error = %error, "reading settings: {error}, running on defaults");
        }
        Loaded {
            config: Config::default(),
            hr_osc: None,
        }
    }

    pub(crate) fn load_existing(&self) -> Option<Config> {
        for _ in 0..5 {
            match std::fs::read_to_string(&self.path) {
                Ok(text) => {
                    let parsed = serde_json::from_str::<serde_json::Value>(&text).ok()?;
                    return parsed.is_object().then(|| Config::from_json(&text));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
            }
        }
        None
    }

    pub(crate) fn save(&self, config: &Config) {
        let Ok(mut text) = serde_json::to_string_pretty(config) else {
            return;
        };
        text.push('\n');
        if let Err(error) = crate::atomic_fs::write(&self.path, text.as_bytes()) {
            tracing::error!(error = %error, "saving settings: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Service;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let root =
                std::env::temp_dir().join(format!("heartwire-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Scratch(root)
        }

        fn hr_osc(&self, json: &str) -> PathBuf {
            let dir = self.0.join("me.kamyu.hr-osc").join("data");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("config.json");
            std::fs::write(&path, json).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn first_run_offers_hr_osc_settings_without_applying_them() {
        let scratch = Scratch::new("first-run");
        let found = scratch.hr_osc(r#"{"service_type":"http","max_heart_rate":190}"#);
        let loaded = Store::new(&scratch.0.join("heartwire")).load();
        assert_eq!(loaded.config, Config::default());
        assert_eq!(loaded.hr_osc.as_deref(), Some(found.as_path()));
        let imported = read_hr_osc(&found).unwrap();
        assert_eq!(imported.service_type, Service::Http);
        assert_eq!(imported.max_heart_rate, 190);
    }

    #[test]
    fn the_offer_is_made_only_once() {
        let scratch = Scratch::new("second-run");
        scratch.hr_osc(r#"{"service_type":"http"}"#);
        let store = Store::new(&scratch.0.join("heartwire"));
        assert!(store.load().hr_osc.is_some());
        assert!(store.load().hr_osc.is_none());
    }

    #[test]
    fn load_existing_returns_none_when_missing_or_corrupt() {
        let scratch = Scratch::new("load-existing");
        let dir = scratch.0.join("heartwire");
        let store = Store::new(&dir);
        assert!(store.load_existing().is_none());

        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), "{truncated").unwrap();
        assert!(store.load_existing().is_none());

        std::fs::write(dir.join("config.json"), r#"{"osc_client_port":9123}"#).unwrap();
        let loaded = store.load_existing().expect("valid json object loads");
        assert_eq!(loaded.osc_client_port, 9123);
    }

    #[test]
    fn no_offer_without_hr_osc() {
        let scratch = Scratch::new("no-hr-osc");
        assert!(
            Store::new(&scratch.0.join("heartwire"))
                .load()
                .hr_osc
                .is_none()
        );
    }

    #[test]
    fn saved_settings_round_trip() {
        let scratch = Scratch::new("round-trip");
        let store = Store::new(&scratch.0.join("heartwire"));
        let mut config = store.load().config;
        config.max_heart_rate = 210;
        store.save(&config);
        assert_eq!(
            Store::new(&scratch.0.join("heartwire")).load().config,
            config
        );
    }

    #[test]
    fn an_unreadable_file_is_never_overwritten() {
        let scratch = Scratch::new("unreadable");
        let dir = scratch.0.join("heartwire");
        std::fs::create_dir_all(dir.join("config.json")).unwrap();
        let loaded = Store::new(&dir).load();
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.hr_osc.is_none());
        assert!(
            dir.join("config.json").is_dir(),
            "the unreadable path is left alone"
        );
    }
}
