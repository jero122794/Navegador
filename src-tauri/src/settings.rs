//! Ajustes persistentes: un JSON pequeño en el directorio de configuración del usuario.
//! Se leen antes de iniciar Tauri porque el modo ahorro cambia variables del motor
//! que WebKitGTK solo lee al arrancar.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Modo ahorro: sin composición por GPU (Linux), caché del motor mínima (Linux)
    /// y suspensión de pestañas al minuto (todas las plataformas).
    pub saver: bool,
    /// Bloqueo de anuncios y rastreadores (de momento solo en Linux).
    pub blocker: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            saver: false,
            blocker: true,
        }
    }
}

/// Directorio de configuración de Brisa: ajustes y listas de bloqueo del usuario.
pub fn config_dir() -> Option<PathBuf> {
    path().and_then(|p| p.parent().map(PathBuf::from))
}

fn path() -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.map(|b| b.join("brisa").join("settings.json"))
}

pub fn load() -> Settings {
    let mut s: Settings = path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    // BRISA_SAVER=1/0 fuerza el modo sin tocar el archivo (lo usa scripts/medir.sh).
    if let Ok(v) = std::env::var("BRISA_SAVER") {
        s.saver = v == "1";
    }
    s
}

pub fn save(settings: &Settings) -> std::io::Result<()> {
    let Some(p) = path() else {
        return Ok(());
    };
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(p, serde_json::to_vec_pretty(settings).unwrap_or_default())
}
