// Brisa: navegador ligero sobre el webview del sistema.
// Linux: WebKitGTK · macOS: WKWebView · Windows: WebView2.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
mod linux_layout;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
#[cfg(not(target_os = "linux"))]
use tauri::WindowEvent;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, State, Url, Webview, WebviewUrl};

/// Altura de la barra superior (pestañas + barra de direcciones), en píxeles lógicos.
const CHROME_HEIGHT: f64 = 80.0;
const HOME_URL: &str = "https://duckduckgo.com/";
const SEARCH_URL: &str = "https://duckduckgo.com/?q=";
/// Tiempo de inactividad tras el que se suspende una pestaña (configurable con BRISA_SUSPEND_SECS).
const DEFAULT_SUSPEND_SECS: u64 = 300;

/// Se inyecta en cada página: atajos de teclado globales, aunque el foco esté en el contenido.
/// Los comandos que necesitan al navegador se envían como navegación a `brisa://cmd/<nombre>`,
/// que `on_navigation` intercepta y cancela. Así las webs nunca reciben acceso IPC.
const SHORTCUTS_JS: &str = r#"(function () {
  if (window.top !== window) return;
  addEventListener('keydown', function (e) {
    var m = e.ctrlKey || e.metaKey, k = e.key.length === 1 ? e.key.toLowerCase() : e.key, c = null;
    if (k === 'F12' || (m && e.shiftKey && k === 'i')) c = 'devtools';
    else if (m && k === 't') c = 'new-tab';
    else if (m && k === 'w') c = 'close-tab';
    else if (m && k === 'l') c = 'focus-address';
    else if (m && k === 'Tab') c = e.shiftKey ? 'prev-tab' : 'next-tab';
    else if (k === 'F5' || (m && k === 'r')) { e.preventDefault(); location.reload(); return; }
    else if (e.altKey && k === 'ArrowLeft') { e.preventDefault(); history.back(); return; }
    else if (e.altKey && k === 'ArrowRight') { e.preventDefault(); history.forward(); return; }
    if (c) { e.preventDefault(); e.stopPropagation(); location.href = 'brisa://cmd/' + c; }
  }, true);
})();"#;

#[derive(Clone, Serialize)]
struct TabInfo {
    id: u32,
    title: String,
    url: String,
    loading: bool,
    suspended: bool,
}

struct Tab {
    info: TabInfo,
    last_active: Instant,
}

#[derive(Default)]
struct Browser {
    tabs: Vec<Tab>,
    /// Webviews vivas. Una pestaña suspendida no tiene entrada aquí: no consume memoria del motor.
    views: HashMap<u32, Webview>,
    active: Option<u32>,
    next_id: u32,
}

impl Browser {
    fn tab_mut(&mut self, id: u32) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.info.id == id)
    }
}

type Shared = Mutex<Browser>;

#[derive(Serialize)]
struct Snapshot {
    tabs: Vec<TabInfo>,
    active: Option<u32>,
}

// Regla de concurrencia: nunca se llama a un método de Webview con el Mutex tomado.
// Esos métodos pasan por el hilo principal y sus callbacks también toman el Mutex.

fn snapshot(app: &AppHandle) -> Snapshot {
    let b = app.state::<Shared>();
    let b = b.lock().unwrap();
    Snapshot {
        tabs: b.tabs.iter().map(|t| t.info.clone()).collect(),
        active: b.active,
    }
}

/// Envía el estado a la UI. Usa eval en vez de eventos para no conceder permisos extra.
fn push_ui(app: &AppHandle) {
    let snap = snapshot(app);
    if let (Some(ui), Ok(json)) = (app.get_webview("ui"), serde_json::to_string(&snap)) {
        let _ = ui.eval(format!("window.brisaUpdate && window.brisaUpdate({json})"));
    }
}

fn ui_eval(app: &AppHandle, js: &str) {
    if let Some(ui) = app.get_webview("ui") {
        let _ = ui.eval(js);
    }
}

fn content_bounds(app: &AppHandle) -> (LogicalPosition<f64>, LogicalSize<f64>) {
    let window = app.get_window("main").expect("ventana principal");
    let scale = window.scale_factor().unwrap_or(1.0);
    let size = window.inner_size().unwrap_or_default().to_logical::<f64>(scale);
    (
        LogicalPosition::new(0.0, CHROME_HEIGHT),
        LogicalSize::new(size.width, (size.height - CHROME_HEIGHT).max(0.0)),
    )
}

/// Convierte lo escrito en la barra de direcciones en una URL: dirección o búsqueda.
fn resolve_input(input: &str) -> Url {
    let s = input.trim();
    let search = || Url::parse(&format!("{SEARCH_URL}{}", urlencode(s))).unwrap();
    if s.is_empty() {
        return Url::parse(HOME_URL).unwrap();
    }
    if s.contains(' ') {
        return search();
    }
    if let Ok(u) = Url::parse(s) {
        if matches!(u.scheme(), "http" | "https" | "file" | "about" | "data") {
            return u;
        }
    }
    let host = s.split(['/', '?', '#']).next().unwrap_or("");
    let is_local = host.starts_with("localhost") || host.starts_with("127.0.0.1");
    if is_local {
        return Url::parse(&format!("http://{s}")).unwrap_or_else(|_| search());
    }
    if host.contains('.') && !host.ends_with('.') {
        return Url::parse(&format!("https://{s}")).unwrap_or_else(|_| search());
    }
    search()
}

fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn spawn_view(app: &AppHandle, id: u32, url: Url) -> tauri::Result<Webview> {
    let window = app.get_window("main").expect("ventana principal");
    let (pos, size) = content_bounds(app);
    let (a1, a2, a3, a4) = (app.clone(), app.clone(), app.clone(), app.clone());

    let builder = WebviewBuilder::new(format!("tab-{id}"), WebviewUrl::External(url))
        .initialization_script(SHORTCUTS_JS)
        .on_navigation(move |u| {
            if u.scheme() == "brisa" {
                let cmd = u.path().trim_start_matches('/').to_string();
                let app = a1.clone();
                // Fuera del callback del motor: evita reentradas en el hilo principal.
                std::thread::spawn(move || run_command(&app, &cmd));
                return false;
            }
            true
        })
        .on_document_title_changed(move |_, title| {
            if let Some(t) = a2.state::<Shared>().lock().unwrap().tab_mut(id) {
                t.info.title = title;
            }
            push_ui(&a2);
        })
        .on_page_load(move |_, payload| {
            if let Some(t) = a3.state::<Shared>().lock().unwrap().tab_mut(id) {
                t.info.url = payload.url().to_string();
                t.info.loading = matches!(payload.event(), PageLoadEvent::Started);
            }
            push_ui(&a3);
        })
        .on_new_window(move |u, _| {
            // target=_blank y window.open se abren como pestaña, no como ventana nueva.
            let app = a4.clone();
            std::thread::spawn(move || {
                let _ = open_tab(&app, Some(u));
            });
            NewWindowResponse::Deny
        });

    let view = window.add_child(builder, pos, size)?;
    #[cfg(target_os = "linux")]
    linux_layout::adopt(&view, None);
    Ok(view)
}

fn open_tab(app: &AppHandle, url: Option<Url>) -> tauri::Result<()> {
    let url = url.unwrap_or_else(|| Url::parse(HOME_URL).unwrap());
    let id = {
        let state = app.state::<Shared>();
        let mut b = state.lock().unwrap();
        b.next_id += 1;
        let id = b.next_id;
        b.tabs.push(Tab {
            info: TabInfo {
                id,
                title: "Nueva pestaña".into(),
                url: url.to_string(),
                loading: true,
                suspended: false,
            },
            last_active: Instant::now(),
        });
        id
    };
    let view = spawn_view(app, id, url)?;
    app.state::<Shared>().lock().unwrap().views.insert(id, view);
    activate(app, id)
}

fn activate(app: &AppHandle, id: u32) -> tauri::Result<()> {
    // 1. Si estaba suspendida, se recrea su webview con la última URL conocida.
    let revive = {
        let state = app.state::<Shared>();
        let b = state.lock().unwrap();
        match b.tabs.iter().find(|t| t.info.id == id) {
            None => return Ok(()),
            Some(t) if !b.views.contains_key(&id) => Some(t.info.url.clone()),
            Some(_) => None,
        }
    };
    if let Some(url) = revive {
        let url = Url::parse(&url).unwrap_or_else(|_| Url::parse(HOME_URL).unwrap());
        let view = spawn_view(app, id, url)?;
        let state = app.state::<Shared>();
        let mut b = state.lock().unwrap();
        b.views.insert(id, view);
        if let Some(t) = b.tab_mut(id) {
            t.info.suspended = false;
        }
    }

    // 2. Se muestra la activa y se ocultan las demás.
    let (show, hide) = {
        let state = app.state::<Shared>();
        let mut b = state.lock().unwrap();
        b.active = Some(id);
        if let Some(t) = b.tab_mut(id) {
            t.last_active = Instant::now();
        }
        let show = b.views.get(&id).cloned();
        let hide: Vec<Webview> = b
            .views
            .iter()
            .filter(|(k, _)| **k != id)
            .map(|(_, v)| v.clone())
            .collect();
        (show, hide)
    };
    for v in hide {
        let _ = v.hide();
    }
    if let Some(v) = show {
        // En Linux el tamaño lo gestiona GTK (ver linux_layout).
        #[cfg(not(target_os = "linux"))]
        {
            let (pos, size) = content_bounds(app);
            let _ = v.set_position(pos);
            let _ = v.set_size(size);
        }
        v.show()?;
        let _ = v.set_focus();
    }
    push_ui(app);
    Ok(())
}

fn close_tab(app: &AppHandle, id: u32) -> tauri::Result<()> {
    let (view, next, empty) = {
        let state = app.state::<Shared>();
        let mut b = state.lock().unwrap();
        let Some(idx) = b.tabs.iter().position(|t| t.info.id == id) else {
            return Ok(());
        };
        b.tabs.remove(idx);
        let view = b.views.remove(&id);
        let next = if b.active == Some(id) {
            b.active = None;
            b.tabs
                .get(idx.min(b.tabs.len().saturating_sub(1)))
                .map(|t| t.info.id)
        } else {
            None
        };
        (view, next, b.tabs.is_empty())
    };
    if let Some(v) = view {
        let _ = v.close();
    }
    if empty {
        return open_tab(app, None);
    }
    if let Some(n) = next {
        activate(app, n)?;
    } else {
        push_ui(app);
    }
    Ok(())
}

fn active_view(app: &AppHandle) -> Option<Webview> {
    let state = app.state::<Shared>();
    let b = state.lock().unwrap();
    b.active.and_then(|id| b.views.get(&id).cloned())
}

fn cycle_tab(app: &AppHandle, step: isize) {
    let target = {
        let state = app.state::<Shared>();
        let b = state.lock().unwrap();
        let n = b.tabs.len() as isize;
        let cur = b.tabs.iter().position(|t| Some(t.info.id) == b.active);
        cur.map(|i| b.tabs[((i as isize + step).rem_euclid(n)) as usize].info.id)
    };
    if let Some(id) = target {
        let _ = activate(app, id);
    }
}

fn run_command(app: &AppHandle, cmd: &str) {
    match cmd {
        "new-tab" => {
            let _ = open_tab(app, None);
            ui_eval(app, "window.brisaFocusAddress && window.brisaFocusAddress()");
        }
        "close-tab" => {
            let active = app.state::<Shared>().lock().unwrap().active;
            if let Some(id) = active {
                let _ = close_tab(app, id);
            }
        }
        "focus-address" => {
            if let Some(ui) = app.get_webview("ui") {
                let _ = ui.set_focus();
            }
            ui_eval(app, "window.brisaFocusAddress && window.brisaFocusAddress()");
        }
        "next-tab" => cycle_tab(app, 1),
        "prev-tab" => cycle_tab(app, -1),
        "devtools" => {
            if let Some(v) = active_view(app) {
                if v.is_devtools_open() {
                    v.close_devtools();
                } else {
                    v.open_devtools();
                }
            }
        }
        "back" => eval_active(app, "history.back()"),
        "forward" => eval_active(app, "history.forward()"),
        "reload" => {
            if let Some(v) = active_view(app) {
                let _ = v.reload();
            }
        }
        "stop" => eval_active(app, "window.stop()"),
        _ => {}
    }
}

fn eval_active(app: &AppHandle, js: &str) {
    if let Some(v) = active_view(app) {
        let _ = v.eval(js);
    }
}

/// Tamaño inicial: el 85 % del área útil del monitor, con 1200x800 como máximo.
/// Evita ventanas más grandes que la pantalla en portátiles de 768 px de alto.
fn fit_to_monitor(window: &tauri::Window) {
    let Ok(Some(monitor)) = window.current_monitor() else {
        return;
    };
    let scale = monitor.scale_factor();
    let origin = monitor.work_area().position.to_logical::<f64>(scale);
    let area = monitor.work_area().size.to_logical::<f64>(scale);
    let w = (area.width * 0.85).min(1200.0).max(480.0);
    let h = (area.height * 0.85).min(800.0).max(320.0);
    let _ = window.set_size(LogicalSize::new(w, h));
    // Posición calculada a mano: `center()` usa el tamaño anterior si GTK aún no ha
    // aplicado el nuevo, y en X11 la ventana quedaba medio fuera de la pantalla.
    let _ = window.set_position(LogicalPosition::new(
        origin.x + (area.width - w) / 2.0,
        origin.y + (area.height - h) / 2.0,
    ));
}

/// Ajusta las webviews al nuevo tamaño de la ventana (macOS y Windows).
#[cfg(not(target_os = "linux"))]
fn relayout(app: &AppHandle) {
    let window = app.get_window("main").expect("ventana principal");
    let scale = window.scale_factor().unwrap_or(1.0);
    let size = window.inner_size().unwrap_or_default().to_logical::<f64>(scale);
    if let Some(ui) = app.get_webview("ui") {
        let _ = ui.set_size(LogicalSize::new(size.width, CHROME_HEIGHT));
    }
    if let Some(v) = active_view(app) {
        let (pos, sz) = content_bounds(app);
        let _ = v.set_position(pos);
        let _ = v.set_size(sz);
    }
}

/// Hilo de mantenimiento:
/// - Suspende pestañas inactivas (destruye su webview y libera la memoria del motor).
/// - Sincroniza la URL de la pestaña activa, que en las SPA cambia sin recargar la página.
fn maintenance_loop(app: AppHandle) {
    let suspend_after = Duration::from_secs(
        std::env::var("BRISA_SUSPEND_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_SUSPEND_SECS),
    );
    let mut ticks: u64 = 0;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        ticks += 1;

        if let Some(v) = active_view(&app) {
            if let Ok(url) = v.url() {
                let url = url.to_string();
                let state = app.state::<Shared>();
                let changed = {
                    let mut b = state.lock().unwrap();
                    let id = b.active;
                    match id.and_then(|id| b.tab_mut(id)) {
                        Some(t) if t.info.url != url => {
                            t.info.url = url;
                            true
                        }
                        _ => false,
                    }
                };
                if changed {
                    push_ui(&app);
                }
            }
            // El motor no siempre notifica el título en la primera carga: se lee también aquí.
            let app2 = app.clone();
            let _ = v.eval_with_callback("[document.title, document.readyState]", move |json| {
                let Ok((title, ready)) = serde_json::from_str::<(String, String)>(&json) else {
                    return;
                };
                let changed = {
                    let state = app2.state::<Shared>();
                    let mut b = state.lock().unwrap();
                    let id = b.active;
                    match id.and_then(|id| b.tab_mut(id)) {
                        Some(t) => {
                            let loading = ready != "complete";
                            let new_title = !title.is_empty() && t.info.title != title;
                            if new_title {
                                t.info.title = title;
                            }
                            let new_loading = t.info.loading != loading;
                            t.info.loading = loading;
                            new_title || new_loading
                        }
                        None => false,
                    }
                };
                if changed {
                    push_ui(&app2);
                }
            });
        }

        if ticks % 15 != 0 {
            continue;
        }
        let victims: Vec<(u32, Webview)> = {
            let state = app.state::<Shared>();
            let b = state.lock().unwrap();
            b.tabs
                .iter()
                .filter(|t| Some(t.info.id) != b.active)
                .filter(|t| t.last_active.elapsed() >= suspend_after)
                .filter_map(|t| b.views.get(&t.info.id).map(|v| (t.info.id, v.clone())))
                .collect()
        };
        if victims.is_empty() {
            continue;
        }
        for (id, view) in victims {
            let url = view.url().ok().map(|u| u.to_string());
            let _ = view.close();
            let state = app.state::<Shared>();
            let mut b = state.lock().unwrap();
            b.views.remove(&id);
            if let Some(t) = b.tab_mut(id) {
                t.info.suspended = true;
                t.info.loading = false;
                if let Some(u) = url {
                    t.info.url = u;
                }
            }
        }
        push_ui(&app);
    }
}

// ---- Comandos invocados por la UI (solo la webview "ui" tiene acceso IPC) ----

#[tauri::command]
async fn ui_ready(app: AppHandle) {
    push_ui(&app);
}

#[tauri::command]
async fn new_tab(app: AppHandle, input: Option<String>) -> Result<(), String> {
    let url = input.as_deref().map(resolve_input);
    open_tab(&app, url).map_err(|e| e.to_string())
}

#[tauri::command]
async fn select_tab(app: AppHandle, id: u32) -> Result<(), String> {
    activate(&app, id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn remove_tab(app: AppHandle, id: u32) -> Result<(), String> {
    close_tab(&app, id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn navigate(app: AppHandle, input: String) -> Result<(), String> {
    let url = resolve_input(&input);
    match active_view(&app) {
        Some(v) => {
            {
                let state = app.state::<Shared>();
                let mut b = state.lock().unwrap();
                let id = b.active;
                if let Some(t) = id.and_then(|id| b.tab_mut(id)) {
                    t.info.url = url.to_string();
                }
            }
            v.navigate(url).map_err(|e| e.to_string())?;
            let _ = v.set_focus();
            Ok(())
        }
        None => open_tab(&app, Some(url)).map_err(|e| e.to_string()),
    }
}

#[tauri::command]
async fn command(app: AppHandle, name: String) {
    run_command(&app, &name);
}

#[tauri::command]
async fn memory_usage(state: State<'_, Shared>) -> Result<serde_json::Value, String> {
    let (live, suspended) = {
        let b = state.lock().unwrap();
        (b.views.len(), b.tabs.len() - b.views.len())
    };
    Ok(serde_json::json!({ "live": live, "suspended": suspended, "rss_mb": rss_mb() }))
}

/// Memoria real del navegador (PSS: reparte las páginas compartidas entre procesos,
/// así no se cuentan varias veces las librerías). Suma el proceso principal y los hijos del motor.
#[cfg(target_os = "linux")]
fn rss_mb() -> Option<f64> {
    use std::fs;
    let me = std::process::id();
    let mut parents: HashMap<u32, u32> = HashMap::new();
    let mut rss: HashMap<u32, u64> = HashMap::new();
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
            continue;
        };
        for line in status.lines() {
            if let Some(v) = line.strip_prefix("PPid:") {
                parents.insert(pid, v.trim().parse().unwrap_or(0));
            }
        }
        let pss = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok().and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Pss:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        });
        if let Some(kb) = pss {
            rss.insert(pid, kb);
        }
    }
    let descends = |mut p: u32| loop {
        if p == me {
            return true;
        }
        match parents.get(&p) {
            Some(&pp) if pp != 0 && pp != p => p = pp,
            _ => return false,
        }
    };
    let total: u64 = rss
        .iter()
        .filter(|(pid, _)| descends(**pid))
        .map(|(_, kb)| kb)
        .sum();
    Some(total as f64 / 1024.0)
}

#[cfg(not(target_os = "linux"))]
fn rss_mb() -> Option<f64> {
    // En macOS los procesos de WebKit no son hijos directos; se medirá en la fase 2.
    None
}

fn main() {
    tauri::Builder::default()
        .manage(Shared::default())
        .invoke_handler(tauri::generate_handler![
            ui_ready,
            new_tab,
            select_tab,
            remove_tab,
            navigate,
            command,
            memory_usage
        ])
        .setup(|app| {
            let window = tauri::window::WindowBuilder::new(app, "main")
                .title("Brisa")
                .inner_size(1200.0, 800.0)
                .min_inner_size(480.0, 320.0)
                .build()?;
            fit_to_monitor(&window);
            let width = window
                .inner_size()?
                .to_logical::<f64>(window.scale_factor()?)
                .width;
            let _ui = window.add_child(
                WebviewBuilder::new("ui", WebviewUrl::App("index.html".into())),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(width, CHROME_HEIGHT),
            )?;
            #[cfg(target_os = "linux")]
            linux_layout::adopt(&_ui, Some(CHROME_HEIGHT as i32));

            #[cfg(not(target_os = "linux"))]
            let handle = app.handle().clone();
            #[cfg(not(target_os = "linux"))]
            window.on_window_event(move |e| {
                if matches!(e, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
                    relayout(&handle);
                }
            });

            let handle = app.handle().clone();
            let initial = std::env::args().nth(1).map(|a| resolve_input(&a));
            std::thread::spawn(move || {
                let _ = open_tab(&handle, initial);
            });

            let handle = app.handle().clone();
            std::thread::spawn(move || maintenance_loop(handle));
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error al iniciar Brisa");
}

#[cfg(test)]
mod tests {
    use super::resolve_input;

    #[test]
    fn resuelve_direcciones_y_busquedas() {
        assert_eq!(resolve_input("example.com").as_str(), "https://example.com/");
        assert_eq!(resolve_input("localhost:3000/x").as_str(), "http://localhost:3000/x");
        assert_eq!(resolve_input("http://a.b/c").as_str(), "http://a.b/c");
        assert!(resolve_input("rust webkit").as_str().starts_with("https://duckduckgo.com/?q=rust+webkit"));
        assert!(resolve_input("hola").as_str().starts_with("https://duckduckgo.com/?q=hola"));
        assert_eq!(resolve_input("").as_str(), "https://duckduckgo.com/");
    }
}
