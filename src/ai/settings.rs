use crate::global_application_state::CONFIG_FOLDER;
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

/// These are separate from profiles because profiles are meant to be exported and shared, and
/// this file has API keys.
const AI_SETTINGS_FILENAME: &'static str = "ai.json";

pub const MIN_INTERVAL_SECS: u32 = 1;
pub const MAX_INTERVAL_SECS: u32 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    ChatGpt,
    Claude,
    /// Anything that supports OpenAI's chat completions, like Ollama, OpenRouter, or Gemini
    OpenAiCompatible,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 3] = [
        ProviderKind::ChatGpt,
        ProviderKind::Claude,
        ProviderKind::OpenAiCompatible,
    ];

    /// Used when the API key is left empty in the settings.
    pub fn api_key_env(&self) -> Option<&'static str> {
        match self {
            ProviderKind::ChatGpt => Some("OPENAI_API_KEY"),
            ProviderKind::Claude => Some("ANTHROPIC_API_KEY"),
            ProviderKind::OpenAiCompatible => None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderSettings {
    pub api_key: String,
    pub model: String,
    pub base_url: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub provider: ProviderKind,
    pub interval_secs: u32,
    pub chat_gpt: ProviderSettings,
    pub claude: ProviderSettings,
    pub open_ai_compatible: ProviderSettings,
}

impl Default for AiSettings {
    fn default() -> Self {
        let provider = |model: &str, base_url: &str| ProviderSettings {
            api_key: String::new(),
            model: model.into(),
            base_url: base_url.into(),
        };

        Self {
            provider: ProviderKind::ChatGpt,
            interval_secs: 10,
            chat_gpt: provider("gpt-6.2-sol", "https://api.openai.com/v1"),
            claude: provider("claude-opus-5-6", "https://api.anthropic.com"),
            open_ai_compatible: provider("", "http://localhost:11434/v1"),
        }
    }
}

impl AiSettings {
    pub fn active(&self) -> &ProviderSettings {
        match self.provider {
            ProviderKind::ChatGpt => &self.chat_gpt,
            ProviderKind::Claude => &self.claude,
            ProviderKind::OpenAiCompatible => &self.open_ai_compatible,
        }
    }

    pub fn active_mut(&mut self) -> &mut ProviderSettings {
        match self.provider {
            ProviderKind::ChatGpt => &mut self.chat_gpt,
            ProviderKind::Claude => &mut self.claude,
            ProviderKind::OpenAiCompatible => &mut self.open_ai_compatible,
        }
    }

    /// The key from the settings, or from the environment if it isn't set.
    pub fn api_key(&self) -> Option<String> {
        let key = self.active().api_key.trim();

        if !key.is_empty() {
            return Some(key.into());
        }

        std::env::var(self.provider.api_key_env()?)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }
}

static AI_SETTINGS: LazyLock<Mutex<AiSettings>> = LazyLock::new(|| Mutex::new(load()));

pub fn ai_settings_filepath() -> PathBuf {
    CONFIG_FOLDER.join(AI_SETTINGS_FILENAME)
}

fn load() -> AiSettings {
    let Ok(data) = std::fs::read_to_string(ai_settings_filepath()) else {
        return AiSettings::default();
    };

    serde_json::from_str(&data).unwrap_or_else(|e| {
        println!("The AI settings failed to load, using the defaults: {e}");

        AiSettings::default()
    })
}

fn save(settings: &AiSettings, path: &Path) -> std::io::Result<()> {
    let temp = path.with_extension("json.tmp");

    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }

    // The mode is only used when a file is created, so never reuse an old one.
    let _ = std::fs::remove_file(&temp);

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;

    file.write_all(serde_json::to_string_pretty(settings)?.as_bytes())?;

    std::fs::rename(&temp, path)
}

pub fn ai_settings() -> AiSettings {
    AI_SETTINGS.lock().unwrap().clone()
}

pub fn update_ai_settings(change: impl FnOnce(&mut AiSettings)) {
    let mut settings = AI_SETTINGS.lock().unwrap();

    change(&mut settings);

    if let Err(e) = save(&settings, &ai_settings_filepath()) {
        println!("The AI settings failed to save: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn saved_settings_are_private_and_load() {
        let folder = std::env::temp_dir().join(format!("fracture-test-{}", std::process::id()));
        let path = folder.join(AI_SETTINGS_FILENAME);

        let mut settings = AiSettings::default();
        settings.provider = ProviderKind::Claude;
        settings.active_mut().api_key = "secret".into();

        save(&settings, &path).unwrap();
        save(&settings, &path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        let data = std::fs::read_to_string(&path).unwrap();

        std::fs::remove_dir_all(&folder).unwrap();

        assert_eq!(mode & 0o777, 0o600);

        let loaded: AiSettings = serde_json::from_str(&data).unwrap();
        assert_eq!(loaded.provider, ProviderKind::Claude);
        assert_eq!(loaded.api_key().unwrap(), "secret");
        assert_eq!(loaded.chat_gpt.model, settings.chat_gpt.model);
    }
}
