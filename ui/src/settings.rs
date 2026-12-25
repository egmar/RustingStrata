//! Persisted app settings: engine launch configuration (models folder, engine
//! flags, HIP runtime paths) and chat options. Stored as JSON under
//! `%LOCALAPPDATA%\rusting_strata\ui\settings.json`, written atomically
//! (temporary file renamed into place, the engine's own `chats::write` pattern).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Folder of .gguf models the engine serves.
    pub models_dir: String,
    /// Extra flags for `rustingstrata serve`, space separated (`--gpu --backend hip`).
    pub engine_args: String,
    /// Path of the HIP runtime compiler (`hiprtc0717.dll`); empty = the engine's
    /// own search. Needed on machines where ROCm is not on the default path.
    pub hiprtc_path: String,
    /// ROCm tree root, passed to the engine child as `ROCM_PATH` when set.
    pub rocm_path: String,
    /// System prompt prepended to every conversation; empty = none.
    pub system_prompt: String,
    /// Sampling options sent with each chat request; `None` = the engine default.
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub top_k: Option<u32>,
    pub max_tokens: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            models_dir: default_models_dir(),
            engine_args: std::env::var("STRATA_ENGINE_ARGS").unwrap_or_else(|_| "--gpu".into()),
            hiprtc_path: std::env::var("STRATA_HIPRTC").unwrap_or_default(),
            rocm_path: std::env::var("ROCM_PATH").unwrap_or_default(),
            system_prompt: String::new(),
            temperature: None,
            top_p: None,
            top_k: None,
            max_tokens: None,
        }
    }
}

/// The engine's default models folder, overridable with `$STRATA_MODELS_DIR`.
pub fn default_models_dir() -> String {
    if let Ok(dir) = std::env::var("STRATA_MODELS_DIR") {
        return dir;
    }
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
    format!("{base}\\rusting_strata\\models")
}

impl Settings {
    pub fn path() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
        PathBuf::from(base).join("rusting_strata").join("ui").join("settings.json")
    }

    /// Load from disk; missing or corrupt file falls back to defaults.
    pub fn load() -> Self {
        match std::fs::read(Self::path()) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Save atomically: write a temporary file, then rename it into place.
    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, &bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("{}: {e}", path.display())
        })
    }

    /// Engine flags as an argument vector.
    pub fn engine_args_vec(&self) -> Vec<String> {
        self.engine_args
            .split_whitespace()
            .map(str::to_string)
            .collect()
    }

    /// Environment overrides for the engine child process.
    pub fn engine_env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        if !self.hiprtc_path.trim().is_empty() {
            env.push(("STRATA_HIPRTC".into(), self.hiprtc_path.trim().to_string()));
        }
        if !self.rocm_path.trim().is_empty() {
            env.push(("ROCM_PATH".into(), self.rocm_path.trim().to_string()));
        }
        env
    }

    /// The sampling options object sent with each chat request.
    pub fn chat_options(&self) -> serde_json::Value {
        let mut o = serde_json::json!({});
        if let Some(t) = self.temperature {
            o["temperature"] = serde_json::json!(t);
        }
        if let Some(p) = self.top_p {
            o["top_p"] = serde_json::json!(p);
        }
        if let Some(k) = self.top_k {
            o["top_k"] = serde_json::json!(k);
        }
        if let Some(n) = self.max_tokens {
            o["max_tokens"] = serde_json::json!(n);
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// The settings path derives from LOCALAPPDATA, which these tests override;
    /// serialize them so the overrides cannot race.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn defaults_are_sane() {
        let _guard = ENV_LOCK.lock().unwrap();
        for k in ["STRATA_ENGINE_ARGS", "STRATA_HIPRTC", "ROCM_PATH", "STRATA_MODELS_DIR"] {
            unsafe { std::env::remove_var(k) };
        }
        let s = Settings::default();
        assert!(!s.models_dir.is_empty());
        assert_eq!(s.engine_args_vec(), vec!["--gpu".to_string()]);
        assert!(s.engine_env().is_empty());
        assert_eq!(s.chat_options(), serde_json::json!({}));
    }

    #[test]
    fn env_overrides_and_chat_options() {
        let mut s = Settings::default();
        s.hiprtc_path = " D:/Tools/AMD/TheRock/bin/hiprtc0717.dll ".into();
        s.rocm_path = "D:/Tools/AMD/TheRock".into();
        s.temperature = Some(0.5);
        s.top_k = Some(40);
        let env = s.engine_env();
        assert_eq!(
            env,
            vec![
                ("STRATA_HIPRTC".to_string(), "D:/Tools/AMD/TheRock/bin/hiprtc0717.dll".to_string()),
                ("ROCM_PATH".to_string(), "D:/Tools/AMD/TheRock".to_string())
            ]
        );
        let o = s.chat_options();
        assert_eq!(o["temperature"], 0.5);
        assert_eq!(o["top_k"], 40);
        assert!(o.get("top_p").is_none());
    }

    #[test]
    fn save_load_round_trip() {
        let _guard = ENV_LOCK.lock().unwrap();
        // Redirect the settings file into a temp directory for the test.
        let dir = std::env::temp_dir().join(format!("strata-ui-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("LOCALAPPDATA", &dir) };
        let mut s = Settings::default();
        s.models_dir = "D:/models".into();
        s.engine_args = "--gpu --backend hip --ctx 8192".into();
        s.system_prompt = "Be brief.".into();
        s.max_tokens = Some(128);
        s.save().unwrap();
        let loaded = Settings::load();
        assert_eq!(loaded, s);
        assert_eq!(loaded.engine_args_vec(), vec!["--gpu", "--backend", "hip", "--ctx", "8192"]);
        // A corrupt file falls back to defaults rather than failing.
        std::fs::write(Settings::path(), b"not json").unwrap();
        assert_eq!(Settings::load(), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_json_keeps_defaults_for_missing_fields() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("strata-ui-settings-partial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("LOCALAPPDATA", &dir) };
        std::fs::create_dir_all(Settings::path().parent().unwrap()).unwrap();
        std::fs::write(Settings::path(), r#"{"models_dir": "D:/x"}"#).unwrap();
        let s = Settings::load();
        assert_eq!(s.models_dir, "D:/x");
        assert_eq!(s.engine_args, "--gpu");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
