//! Datos del usuario en `~/.config/brisa/`: sesión, historial y favoritos.
//!
//! - `sesion.json`: las pestañas abiertas; se reescribe cuando cambian.
//! - `historial.jsonl`: una línea por visita o cambio de título, solo se añade al final.
//!   Al arrancar se agrega en memoria (una entrada por URL) y se compacta si crece.
//! - `favoritos.json`: la lista de favoritos.
//!
//! Archivos de texto en vez de SQLite: a esta escala bastan y no añaden peso al binario.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const SESSION_FILE: &str = "sesion.json";
const HISTORY_FILE: &str = "historial.jsonl";
const BOOKMARKS_FILE: &str = "favoritos.json";
/// Marca de «Brisa en uso»: contiene el PID y se borra al cerrar bien.
const RUNNING_FILE: &str = "en-uso";
/// Por encima de este tamaño el historial se compacta al arrancar.
const HISTORY_COMPACT_BYTES: u64 = 2 * 1024 * 1024;
/// Entradas que se conservan al compactar.
const HISTORY_KEEP: usize = 5000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    #[serde(default = "one")]
    pub zoom: f64,
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub tabs: Vec<SessionTab>,
    pub active: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    pub url: String,
    pub title: String,
}

/// Una línea del historial: visita (`v = 1`) o actualización de título (`v = 0`).
#[derive(Serialize, Deserialize)]
struct HistoryLine {
    u: String,
    #[serde(default)]
    t: String,
    #[serde(default)]
    ts: u64,
    #[serde(default)]
    v: u32,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visits: u32,
    pub last: u64,
}

#[derive(Default)]
pub struct Store {
    history: HashMap<String, HistoryEntry>,
    bookmarks: Vec<Bookmark>,
    last_session: Option<Session>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn file(name: &str) -> Option<PathBuf> {
    let dir = crate::settings::config_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(name))
}

/// ¿La ejecución anterior terminó en un fallo? Lo es si quedó su marca y su proceso ya no existe.
/// Deja la marca de esta ejecución.
pub fn mark_running() -> bool {
    let Some(path) = file(RUNNING_FILE) else {
        return false;
    };
    let crashed = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .is_some_and(|pid| !process_alive(pid));
    let _ = std::fs::write(&path, std::process::id().to_string());
    crashed
}

/// Cierre limpio: se borra la marca, solo si es la de este proceso.
pub fn mark_clean_exit() {
    if let Some(path) = file(RUNNING_FILE) {
        let ours = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            == Some(std::process::id());
        if ours {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn process_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    if cfg!(target_os = "linux") {
        // Vivo y siendo Brisa: un PID reutilizado por otro programa no cuenta.
        std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .is_ok_and(|c| c.trim() == "brisa")
    } else {
        // Sin /proc no se puede comprobar: se supone que no sigue vivo (el modo seguro no hace daño).
        false
    }
}

/// URLs que no merecen historial: internas, vacías o de datos.
pub fn recordable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

impl Store {
    pub fn load() -> Self {
        let mut store = Store {
            bookmarks: file(BOOKMARKS_FILE)
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            ..Default::default()
        };
        if let Some(path) = file(HISTORY_FILE) {
            if let Ok(content) = std::fs::read_to_string(&path) {
                store.history = aggregate(&content);
                let big = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > HISTORY_COMPACT_BYTES;
                if big {
                    store.compact_history(&path);
                }
            }
        }
        store
    }

    // ---- Sesión ----

    pub fn read_session() -> Option<Session> {
        file(SESSION_FILE)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .filter(|s: &Session| !s.tabs.is_empty())
    }

    /// Guarda la sesión solo si ha cambiado desde la última vez.
    pub fn save_session(&mut self, session: Session) {
        if self.last_session.as_ref() == Some(&session) {
            return;
        }
        if let (Some(path), Ok(json)) = (file(SESSION_FILE), serde_json::to_vec_pretty(&session)) {
            // Escritura atómica: si Brisa se cierra a medias, la sesión anterior sigue intacta.
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
                self.last_session = Some(session);
            }
        }
    }

    // ---- Historial ----

    fn append(&self, line: &HistoryLine) {
        let Some(path) = file(HISTORY_FILE) else {
            return;
        };
        let Ok(json) = serde_json::to_string(line) else {
            return;
        };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{json}");
        }
    }

    pub fn record_visit(&mut self, url: &str, title: &str) {
        if !recordable(url) {
            return;
        }
        let ts = now();
        let e = self.history.entry(url.to_string()).or_insert_with(|| HistoryEntry {
            url: url.to_string(),
            title: String::new(),
            visits: 0,
            last: 0,
        });
        // Una recarga o un evento repetido en menos de 2 s no cuenta como otra visita.
        if ts.saturating_sub(e.last) < 2 && e.visits > 0 {
            return;
        }
        e.visits += 1;
        e.last = ts;
        if !title.is_empty() {
            e.title = title.to_string();
        }
        self.append(&HistoryLine { u: url.into(), t: title.into(), ts, v: 1 });
    }

    pub fn record_title(&mut self, url: &str, title: &str) {
        if !recordable(url) || title.is_empty() {
            return;
        }
        // El título puede llegar antes de que termine la carga (y de que exista la visita):
        // se crea la entrada sin visitas y la visita la completará después.
        let e = self.history.entry(url.to_string()).or_insert_with(|| HistoryEntry {
            url: url.to_string(),
            title: String::new(),
            visits: 0,
            last: now(),
        });
        if e.title == title {
            return;
        }
        e.title = title.to_string();
        let ts = e.last;
        self.append(&HistoryLine { u: url.into(), t: title.into(), ts, v: 0 });
    }

    fn compact_history(&mut self, path: &PathBuf) {
        let mut entries: Vec<&HistoryEntry> = self.history.values().collect();
        entries.sort_by(|a, b| b.last.cmp(&a.last));
        entries.truncate(HISTORY_KEEP);
        let mut out = String::new();
        for e in &entries {
            // Se conserva el número de visitas escribiendo una línea con v = visitas.
            let line = HistoryLine { u: e.url.clone(), t: e.title.clone(), ts: e.last, v: e.visits };
            if let Ok(json) = serde_json::to_string(&line) {
                out.push_str(&json);
                out.push('\n');
            }
        }
        let keep: std::collections::HashSet<String> = entries.iter().map(|e| e.url.clone()).collect();
        self.history.retain(|k, _| keep.contains(k));
        let tmp = path.with_extension("jsonl.tmp");
        if std::fs::write(&tmp, out).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    // ---- Favoritos ----

    pub fn bookmarks(&self) -> Vec<Bookmark> {
        self.bookmarks.clone()
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    /// Añade o quita un favorito. Devuelve si la página queda en favoritos.
    pub fn toggle_bookmark(&mut self, url: &str, title: &str) -> bool {
        let now_bookmarked = if self.is_bookmarked(url) {
            self.bookmarks.retain(|b| b.url != url);
            false
        } else {
            self.bookmarks.insert(0, Bookmark { url: url.into(), title: title.into() });
            true
        };
        if let (Some(path), Ok(json)) = (file(BOOKMARKS_FILE), serde_json::to_vec_pretty(&self.bookmarks)) {
            let _ = std::fs::write(path, json);
        }
        now_bookmarked
    }

    // ---- Sugerencias para la barra de direcciones ----

    /// Favoritos primero y después el historial, ordenado por visitas recientes.
    pub fn suggestions(&self, limit: usize) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .bookmarks
            .iter()
            .map(|b| (b.title.clone(), b.url.clone()))
            .collect();
        let mut hist: Vec<&HistoryEntry> = self
            .history
            .values()
            .filter(|e| !self.is_bookmarked(&e.url))
            .collect();
        let t = now();
        // Puntuación tipo «frecencia»: visitas, con peso decreciente según la antigüedad.
        let score = |e: &HistoryEntry| {
            let days = t.saturating_sub(e.last) as f64 / 86_400.0;
            e.visits as f64 / (1.0 + days / 7.0)
        };
        hist.sort_by(|a, b| score(b).partial_cmp(&score(a)).unwrap_or(std::cmp::Ordering::Equal));
        out.extend(hist.into_iter().map(|e| (e.title.clone(), e.url.clone())));
        out.truncate(limit);
        out
    }
}

/// Agrega las líneas del historial en una entrada por URL.
fn aggregate(content: &str) -> HashMap<String, HistoryEntry> {
    let mut map: HashMap<String, HistoryEntry> = HashMap::new();
    for line in content.lines() {
        let Ok(l) = serde_json::from_str::<HistoryLine>(line) else {
            continue; // Una línea dañada (corte de luz a mitad de escritura) no invalida el resto.
        };
        let e = map.entry(l.u.clone()).or_insert_with(|| HistoryEntry {
            url: l.u.clone(),
            title: String::new(),
            visits: 0,
            last: 0,
        });
        e.visits += l.v;
        e.last = e.last.max(l.ts);
        if !l.t.is_empty() {
            e.title = l.t;
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agrega_visitas_y_titulos() {
        let content = r#"{"u":"https://a.com/","t":"","ts":10,"v":1}
{"u":"https://a.com/","t":"A","ts":10,"v":0}
{"u":"https://a.com/","t":"","ts":20,"v":1}
basura que no es json
{"u":"https://b.com/","t":"B","ts":5,"v":3}"#;
        let m = aggregate(content);
        assert_eq!(m["https://a.com/"].visits, 2);
        assert_eq!(m["https://a.com/"].title, "A");
        assert_eq!(m["https://a.com/"].last, 20);
        assert_eq!(m["https://b.com/"].visits, 3);
    }

    #[test]
    fn sugerencias_favoritos_primero() {
        let mut s = Store::default();
        let t = now();
        for (url, visits) in [("https://mucho.com/", 9), ("https://poco.com/", 1)] {
            s.history.insert(
                url.into(),
                HistoryEntry { url: url.into(), title: url.into(), visits, last: t },
            );
        }
        s.bookmarks.push(Bookmark { url: "https://fav.com/".into(), title: "Fav".into() });
        let urls: Vec<String> = s.suggestions(10).into_iter().map(|(_, u)| u).collect();
        assert_eq!(urls, ["https://fav.com/", "https://mucho.com/", "https://poco.com/"]);
    }

    #[test]
    fn solo_se_registran_webs() {
        assert!(recordable("https://a.com/"));
        assert!(!recordable("about:blank"));
        assert!(!recordable("data:text/html,x"));
    }
}
