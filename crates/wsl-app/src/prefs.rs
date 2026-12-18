use crate::platform::write_text_atomic;
use std::{fs, io, path::Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPrefs {
    pub theme: String,
    pub editor_path: String,
}

impl Default for AppPrefs {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            editor_path: String::new(),
        }
    }
}

impl AppPrefs {
    pub fn load(path: &Path) -> Self {
        let content = fs::read_to_string(path).unwrap_or_default();
        Self::parse(&content)
    }

    pub fn parse(content: &str) -> Self {
        let mut prefs = Self::default();
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, raw)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = parse_value(raw.trim());
            match key {
                "theme" if matches!(value.as_str(), "system" | "dark" | "light") => {
                    prefs.theme = value;
                }
                "editor_path" => {
                    prefs.editor_path = value;
                }
                _ => {}
            }
        }
        prefs
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let theme = if matches!(self.theme.as_str(), "system" | "dark" | "light") {
            self.theme.as_str()
        } else {
            "system"
        };
        let encoded_editor = serde_json::to_string(self.editor_path.trim())
            .unwrap_or_else(|_| "\"\"".into());
        let mut out = format!("theme = \"{theme}\"\n");
        if !self.editor_path.trim().is_empty() {
            out.push_str(&format!("editor_path = {encoded_editor}\n"));
        }
        write_text_atomic(path, &out)
    }
}

fn parse_value(raw: &str) -> String {
    if raw.starts_with('"') {
        serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.trim_matches('"').to_owned())
    } else if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        raw[1..raw.len() - 1].to_owned()
    } else {
        raw.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_legacy_unquoted_theme_and_round_trips_editor_path() {
        let legacy = AppPrefs::parse("theme = dark\n");
        assert_eq!(legacy.theme, "dark");
        assert_eq!(legacy.editor_path, "");

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.toml");
        let saved = AppPrefs {
            theme: "light".into(),
            editor_path: r"C:\Users\demo\AppData\Local\Programs\cursor\Cursor.exe".into(),
        };
        saved.save(&file).unwrap();
        let reloaded = AppPrefs::load(&file);
        assert_eq!(reloaded, saved);

        // Saving theme again preserves editor_path when mutated on the same struct.
        let mut updated = reloaded;
        updated.theme = "system".into();
        updated.save(&file).unwrap();
        let reloaded2 = AppPrefs::load(&file);
        assert_eq!(reloaded2.theme, "system");
        assert_eq!(reloaded2.editor_path, saved.editor_path);
    }
}
