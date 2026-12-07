//! Конфигурация приложения и её безопасная JSON-сериализация.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Режим отображения в системной панели Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DisplayMode {
    /// Встроенная компактная полоса слева от системного трея (+ резервный значок при недоступности).
    #[default]
    TaskbarWidget,
    /// Только системный значок в области уведомлений (трее).
    TrayOnly,
}

/// Сохраняемые настройки пользователя.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub hidden_keys: BTreeSet<String>,
    pub display_mode: DisplayMode,
    pub low_battery_threshold: u8,
    pub poll_interval_secs: u64,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hidden_keys: BTreeSet::new(),
            display_mode: DisplayMode::TaskbarWidget,
            low_battery_threshold: 15,
            poll_interval_secs: 30,
        }
    }
}

impl AppConfig {
    /// Загружает конфиг из JSON-файла, при ошибке чтения или повреждении возвращает настройки по умолчанию.
    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default()
    }

    /// Атомарно сохраняет конфигурацию в JSON, создавая родительский каталог при необходимости.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Переключает видимость устройства на панели задач по его `key`.
    pub fn toggle_hidden(&mut self, key: &str) -> bool {
        if self.hidden_keys.contains(key) {
            self.hidden_keys.remove(key);
            false
        } else {
            self.hidden_keys.insert(key.to_string());
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_fallback() {
        let temp_dir = std::env::temp_dir().join("egoist_battery_cfg_test");
        let _ = fs::remove_dir_all(&temp_dir);
        let cfg_path = temp_dir.join("config.json");

        let mut cfg = AppConfig::default();
        assert!(cfg.toggle_hidden("logi:C53F:1"));
        cfg.display_mode = DisplayMode::TrayOnly;
        cfg.save(&cfg_path).expect("сохранение должно пройти");

        let loaded = AppConfig::load_or_default(&cfg_path);
        assert_eq!(loaded, cfg);

        fs::write(&cfg_path, "{broken json").unwrap();
        let fallback = AppConfig::load_or_default(&cfg_path);
        assert_eq!(fallback, AppConfig::default());

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
