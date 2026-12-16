// Brisa: navegador ligero sobre el webview del sistema.
// Linux: WebKitGTK · macOS: WKWebView · Windows: WebView2.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod blocker;
mod downloads;
#[cfg(target_os = "linux")]
mod linux_blocker;
#[cfg(target_os = "linux")]
mod linux_layout;
#[cfg(target_os = "linux")]
mod native_bar;
mod settings;
mod store;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
#[cfg(not(target_os = "linux"))]
use tauri::WindowEvent;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, Webview, WebviewUrl};

/// Altura de la barra superior (pestañas + barra de direcciones), en píxeles lógicos.
const CHROME_HEIGHT: f64 = 80.0;
const HOME_URL: &str = "https://duckduckgo.com/";
const SEARCH_URL: &str = "https://duckduckgo.com/?q=";
/// Tiempo de inactividad tras el que se suspende una pestaña (configurable con BRISA_SUSPEND_SECS).
const DEFAULT_SUSPEND_SECS: u64 = 300;
/// En modo ahorro las pestañas inactivas se suspenden antes.
const SAVER_SUSPEND_SECS: u64 = 60;
/// Niveles de zoom, como en los navegadores habituales.
const ZOOM_STEPS: [f64; 13] = [0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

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
    else if (m && (k === '+' || k === '=')) c = 'zoom-in';
    else if (m && k === '-') c = 'zoom-out';
    else if (m && k === '0') c = 'zoom-reset';
    if (c) { e.preventDefault(); e.stopPropagation(); location.href = 'brisa://cmd/' + c; }
  }, true);
  var last = 0;
  addEventListener('wheel', function (e) {
    if (!(e.ctrlKey || e.metaKey)) return;
    e.preventDefault();
    var now = Date.now();
    if (now - last < 120) return;
    last = now;
    location.href = 'brisa://cmd/' + (e.deltaY < 0 ? 'zoom-in' : 'zoom-out');
  }, { passive: false, capture: true });
})();"#;

#[derive(Clone, PartialEq, Serialize)]
struct TabInfo {
    id: u32,
    title: String,
    url: String,
    loading: bool,
    suspended: bool,
    zoom: f64,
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
    saver: bool,
    blocker: bool,
    /// Webs donde no se bloquea (bloqueo-excepciones.txt).
    exceptions: Vec<String>,
    /// Las pestañas iniciales ya están abiertas: a partir de aquí se guarda la sesión.
    started: bool,
    /// La ejecución anterior terminó en un fallo: la sesión se restaura sin cargar páginas.
    crashed: bool,
    /// Memoria real medida por el hilo de mantenimiento (solo Linux).
    mem_mb: Option<f64>,
}

impl Browser {
    fn tab_mut(&mut self, id: u32) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.info.id == id)
    }
}

type Shared = Mutex<Browser>;
type StoreState = Mutex<store::Store>;

#[derive(Clone, Serialize)]
struct Snapshot {
    tabs: Vec<TabInfo>,
    active: Option<u32>,
    /// Zoom de la pestaña activa.
    zoom: f64,
    saver: bool,
    blocker: bool,
    /// Web de la pestaña activa, si admite excepción (tiene dominio).
    site: Option<String>,
    /// La web activa está en las excepciones del bloqueo.
    site_allowed: bool,
    /// La página activa está en favoritos.
    bookmarked: bool,
    mem_mb: Option<f64>,
    live: usize,
    suspended: usize,
}

// Regla de concurrencia: nunca se llama a un método de Webview con el Mutex tomado.
// Esos métodos pasan por el hilo principal y sus callbacks también toman el Mutex.

fn snapshot(app: &AppHandle) -> Snapshot {
    let mut snap = browser_snapshot(app);
    // El almacén se consulta con el estado del navegador ya liberado: nunca dos Mutex a la vez.
    if let Some(url) = snap.tabs.iter().find(|t| Some(t.id) == snap.active).map(|t| t.url.clone()) {
        snap.bookmarked = app.state::<StoreState>().lock().unwrap().is_bookmarked(&url);
    }
    snap
}

fn browser_snapshot(app: &AppHandle) -> Snapshot {
    let b = app.state::<Shared>();
    let b = b.lock().unwrap();
    let current = b.active.and_then(|id| b.tabs.iter().find(|t| t.info.id == id));
    let zoom = current.map(|t| t.info.zoom).unwrap_or(1.0);
    let site = current.and_then(|t| blocker::site_of(&t.info.url));
    let site_allowed = site
        .as_deref()
        .is_some_and(|s| blocker::is_allowed(s, &b.exceptions));
    Snapshot {
        tabs: b.tabs.iter().map(|t| t.info.clone()).collect(),
        active: b.active,
        zoom,
        saver: b.saver,
        blocker: b.blocker,
        site,
        site_allowed,
        bookmarked: false,
        mem_mb: b.mem_mb,
        live: b.views.len(),
        suspended: b.tabs.len().saturating_sub(b.views.len()),
    }
}

/// Envía el estado a la barra: nativa en Linux, HTML en el resto.
fn push_ui(app: &AppHandle) {
    let snap = snapshot(app);
    #[cfg(target_os = "linux")]
    {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || native_bar::update(&app2, &snap));
    }
    #[cfg(not(target_os = "linux"))]
    if let (Some(ui), Ok(json)) = (app.get_webview("ui"), serde_json::to_string(&snap)) {
        // eval en vez de eventos: no hace falta conceder permisos extra a la barra.
        let _ = ui.eval(format!("window.brisaUpdate && window.brisaUpdate({json})"));
    }
}

fn focus_address(app: &AppHandle) {
    #[cfg(target_os = "linux")]
    let _ = app.run_on_main_thread(native_bar::focus_address);
    #[cfg(not(target_os = "linux"))]
    if let Some(ui) = app.get_webview("ui") {
        let _ = ui.set_focus();
        let _ = ui.eval("window.brisaFocusAddress && window.brisaFocusAddress()");
    }
}

fn next_zoom(current: f64, direction: i32) -> f64 {
    match direction {
        0 => 1.0,
        d if d > 0 => ZOOM_STEPS
            .iter()
            .copied()
            .find(|z| *z > current + 0.001)
            .unwrap_or(ZOOM_STEPS[ZOOM_STEPS.len() - 1]),
        _ => ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|z| *z < current - 0.001)
            .unwrap_or(ZOOM_STEPS[0]),
    }
}

fn change_zoom(app: &AppHandle, direction: i32) {
    let (view, zoom) = {
        let state = app.state::<Shared>();
        let mut b = state.lock().unwrap();
        let Some(id) = b.active else {
            return;
        };
        let view = b.views.get(&id).cloned();
        let Some(t) = b.tab_mut(id) else {
            return;
        };
        t.info.zoom = next_zoom(t.info.zoom, direction);
        (view, t.info.zoom)
    };
    if let Some(v) = view {
        let _ = v.set_zoom(zoom);
    }
    push_ui(app);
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
    let (a1, a2, a3, a4, a5) = (app.clone(), app.clone(), app.clone(), app.clone(), app.clone());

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
            let url = a2.state::<Shared>().lock().unwrap().tab_mut(id).map(|t| {
                t.info.title = title.clone();
                t.info.url.clone()
            });
            if let Some(url) = url {
                a2.state::<StoreState>().lock().unwrap().record_title(&url, &title);
            }
            push_ui(&a2);
        })
        .on_page_load(move |_, payload| {
            let finished = matches!(payload.event(), PageLoadEvent::Finished);
            let url = payload.url().to_string();
            let title = a3.state::<Shared>().lock().unwrap().tab_mut(id).map(|t| {
                t.info.url = url.clone();
                t.info.loading = !finished;
                t.info.title.clone()
            });
            // La visita se registra sin título: en este momento la pestaña aún puede tener el de la
            // página anterior o el provisional. El título real llega con su propio evento.
            if finished && title.is_some() {
                a3.state::<StoreState>().lock().unwrap().record_visit(&url, "");
            }
            push_ui(&a3);
        })
        .on_download(move |_, event| {
            downloads::handle(&a5, event);
            true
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
    {
        linux_layout::adopt(&view, None);
        downloads::enable(&view);
        let (saver, blocker) = {
            let b = app.state::<Shared>();
            let b = b.lock().unwrap();
            (b.saver, b.blocker)
        };
        if saver {
            linux_layout::set_low_memory(&view);
        }
        linux_blocker::set_enabled(&view, blocker);
    }
    Ok(view)
}

fn new_tab_info(id: u32, url: &Url, suspended: bool) -> TabInfo {
    TabInfo {
        id,
        title: if suspended {
            url.host_str().unwrap_or(url.as_str()).to_string()
        } else {
            "Nueva pestaña".into()
        },
        url: url.to_string(),
        loading: !suspended,
        suspended,
        zoom: 1.0,
    }
}

/// Añade una pestaña sin crear su webview: no consume memoria hasta que se abre.
fn add_suspended_tab(app: &AppHandle, url: Url, title: Option<String>, zoom: f64) {
    let state = app.state::<Shared>();
    let mut b = state.lock().unwrap();
    b.next_id += 1;
    let id = b.next_id;
    let mut info = new_tab_info(id, &url, true);
    if let Some(t) = title.filter(|t| !t.is_empty()) {
        info.title = t;
    }
    info.zoom = zoom;
    b.tabs.push(Tab {
        info,
        last_active: Instant::now(),
    });
}

/// La sesión actual: pestañas con título y zoom, y cuál está activa.
fn current_session(app: &AppHandle) -> store::Session {
    let state = app.state::<Shared>();
    let b = state.lock().unwrap();
    store::Session {
        tabs: b
            .tabs
            .iter()
            .map(|t| store::SessionTab {
                url: t.info.url.clone(),
                title: t.info.title.clone(),
                zoom: t.info.zoom,
            })
            .collect(),
        active: b.tabs.iter().position(|t| Some(t.info.id) == b.active).unwrap_or(0),
    }
}

fn save_session(app: &AppHandle) {
    if !app.state::<Shared>().lock().unwrap().started {
        return;
    }
    let session = current_session(app);
    if !session.tabs.is_empty() {
        app.state::<StoreState>().lock().unwrap().save_session(session);
    }
}

/// Tras un fallo: restaura todas las pestañas sin cargar ninguna, para que la página que
/// tumbó Brisa no lo vuelva a tumbar al arrancar. Se cargan cuando el usuario las abre.
fn restore_session_safe(app: &AppHandle, session: store::Session) {
    let active = session.active.min(session.tabs.len() - 1);
    for t in session.tabs {
        if let Ok(url) = Url::parse(&t.url) {
            add_suspended_tab(app, url, Some(t.title), t.zoom);
        }
    }
    {
        let state = app.state::<Shared>();
        let mut b = state.lock().unwrap();
        b.active = b.tabs.get(active.min(b.tabs.len().saturating_sub(1))).map(|t| t.info.id);
    }
    #[cfg(target_os = "linux")]
    {
        let _ = app.run_on_main_thread(|| {
            native_bar::show_notice(
                "Brisa se cerró inesperadamente. Tus pestañas se han restaurado sin cargar: \
                 ábrelas cuando quieras.",
            )
        });
    }
    push_ui(app);
}

/// Reabre la sesión anterior: solo la pestaña activa se carga, el resto queda suspendido.
fn restore_session(app: &AppHandle, session: store::Session) {
    let active = session.active.min(session.tabs.len() - 1);
    for (i, t) in session.tabs.into_iter().enumerate() {
        let Ok(url) = Url::parse(&t.url) else {
            continue;
        };
        if i == active {
            let _ = open_tab(app, Some(url));
            if (t.zoom - 1.0).abs() > 0.001 {
                let view = {
                    let state = app.state::<Shared>();
                    let mut b = state.lock().unwrap();
                    let id = b.active;
                    if let Some(tab) = id.and_then(|id| b.tab_mut(id)) {
                        tab.info.zoom = t.zoom;
                    }
                    id.and_then(|id| b.views.get(&id).cloned())
                };
                if let Some(v) = view {
                    let _ = v.set_zoom(t.zoom);
                }
            }
        } else {
            add_suspended_tab(app, url, Some(t.title), t.zoom);
        }
    }
    move_active_to(app, active);
    push_ui(app);
}

/// open_tab añade la pestaña activa al final; esto la devuelve a su posición.
fn move_active_to(app: &AppHandle, at: usize) {
    let state = app.state::<Shared>();
    let mut b = state.lock().unwrap();
    if let Some(pos) = b.tabs.iter().position(|t| Some(t.info.id) == b.active) {
        let tab = b.tabs.remove(pos);
        let at = at.min(b.tabs.len());
        b.tabs.insert(at, tab);
    }
}

fn toggle_bookmark(app: &AppHandle) {
    let current = {
        let state = app.state::<Shared>();
        let b = state.lock().unwrap();
        b.active
            .and_then(|id| b.tabs.iter().find(|t| t.info.id == id))
            .map(|t| (t.info.url.clone(), t.info.title.clone()))
    };
    if let Some((url, title)) = current.filter(|(u, _)| store::recordable(u)) {
        app.state::<StoreState>().lock().unwrap().toggle_bookmark(&url, &title);
        push_ui(app);
    }
}

fn bookmarks(app: &AppHandle) -> Vec<store::Bookmark> {
    app.state::<StoreState>().lock().unwrap().bookmarks()
}

fn suggestions(app: &AppHandle, limit: usize) -> Vec<(String, String)> {
    app.state::<StoreState>().lock().unwrap().suggestions(limit)
}

fn open_tab(app: &AppHandle, url: Option<Url>) -> tauri::Result<()> {
    let url = url.unwrap_or_else(|| Url::parse(HOME_URL).unwrap());
    let id = {
        let state = app.state::<Shared>();
        let mut b = state.lock().unwrap();
        b.next_id += 1;
        let id = b.next_id;
        b.tabs.push(Tab {
            info: new_tab_info(id, &url, false),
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
        let zoom = {
            let state = app.state::<Shared>();
            let mut b = state.lock().unwrap();
            b.views.insert(id, view.clone());
            b.tab_mut(id).map(|t| {
                t.info.suspended = false;
                t.info.loading = true;
                t.info.zoom
            })
        };
        if let Some(z) = zoom.filter(|z| (*z - 1.0).abs() > 0.001) {
            let _ = view.set_zoom(z);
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
            focus_address(app);
        }
        "close-tab" => {
            let active = app.state::<Shared>().lock().unwrap().active;
            if let Some(id) = active {
                let _ = close_tab(app, id);
            }
        }
        "focus-address" => focus_address(app),
        "zoom-in" => change_zoom(app, 1),
        "zoom-out" => change_zoom(app, -1),
        "zoom-reset" => change_zoom(app, 0),
        "toggle-site-exception" => toggle_site_exception(app),
        "toggle-bookmark" => toggle_bookmark(app),
        "toggle-blocker" => {
            let on = app.state::<Shared>().lock().unwrap().blocker;
            set_blocker(app, !on);
        }
        "toggle-saver" => {
            let on = app.state::<Shared>().lock().unwrap().saver;
            set_saver(app, !on);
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
        "reload" => match active_view(app) {
            Some(v) => {
                let _ = v.reload();
            }
            // Pestaña activa sin cargar: recargar es cargarla.
            None => {
                let active = app.state::<Shared>().lock().unwrap().active;
                if let Some(id) = active {
                    let _ = activate(app, id);
                }
            }
        },
        "stop" => eval_active(app, "window.stop()"),
        _ => {}
    }
}

/// Aplica el estado del bloqueador a todas las pestañas vivas (al compilar o al cambiarlo).
fn apply_blocker_to_all(app: &AppHandle) {
    let (views, enabled) = {
        let state = app.state::<Shared>();
        let b = state.lock().unwrap();
        (b.views.values().cloned().collect::<Vec<_>>(), b.blocker)
    };
    #[cfg(target_os = "linux")]
    for v in &views {
        linux_blocker::set_enabled(v, enabled);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (views, enabled);
}

fn reload_active(app: &AppHandle) {
    if let Some(v) = active_view(app) {
        let _ = v.reload();
    }
}

/// Permite o vuelve a bloquear anuncios en la web activa. Las excepciones forman parte de las
/// reglas compiladas, así que se recompila el filtro (milisegundos) y se recarga la pestaña.
fn toggle_site_exception(app: &AppHandle) {
    let snap = snapshot(app);
    let Some(site) = snap.site else {
        return;
    };
    let Ok(exceptions) = blocker::set_exception(&site, !snap.site_allowed) else {
        return;
    };
    app.state::<Shared>().lock().unwrap().exceptions = exceptions.clone();
    #[cfg(target_os = "linux")]
    {
        let rules = blocker::rules_with(&exceptions);
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || linux_blocker::compile(&app2, rules, true));
    }
    push_ui(app);
}

/// Activa o desactiva el bloqueo, lo guarda y recarga la pestaña activa para que se note.
fn set_blocker(app: &AppHandle, enable: bool) {
    let mut s = settings::load();
    s.blocker = enable;
    let _ = settings::save(&s);
    app.state::<Shared>().lock().unwrap().blocker = enable;
    apply_blocker_to_all(app);
    reload_active(app);
    push_ui(app);
}

/// Activa o desactiva el modo ahorro y lo guarda.
/// En Linux hace falta reiniciar: WebKitGTK solo lee la composición por GPU al arrancar.
fn set_saver(app: &AppHandle, enable: bool) {
    let mut s = settings::load();
    s.saver = enable;
    let _ = settings::save(&s);
    if cfg!(target_os = "linux") {
        restart_keeping_tabs(app, enable);
    } else {
        app.state::<Shared>().lock().unwrap().saver = enable;
        push_ui(app);
    }
}

/// Reinicia Brisa con las mismas pestañas. Solo la activa se carga; el resto vuelve suspendida.
fn restart_keeping_tabs(app: &AppHandle, saver: bool) {
    let (urls, active) = {
        let state = app.state::<Shared>();
        let b = state.lock().unwrap();
        let urls: Vec<String> = b.tabs.iter().map(|t| t.info.url.clone()).collect();
        let active = b.tabs.iter().position(|t| Some(t.info.id) == b.active).unwrap_or(0);
        (urls, active)
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(format!("--active={active}")).args(urls);
    if saver {
        cmd.env("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
    } else {
        cmd.env_remove("WEBKIT_DISABLE_COMPOSITING_MODE");
    }
    // El ajuste recién guardado manda: un BRISA_SAVER heredado lo anularía.
    cmd.env_remove("BRISA_SAVER");
    if cmd.spawn().is_ok() {
        app.exit(0);
    }
}

/// Lo que escribe el usuario en la barra de direcciones: navega en la pestaña activa.
fn navigate_input(app: &AppHandle, input: &str) {
    let url = resolve_input(input);
    match active_view(app) {
        Some(v) => {
            {
                let state = app.state::<Shared>();
                let mut b = state.lock().unwrap();
                let id = b.active;
                if let Some(t) = id.and_then(|id| b.tab_mut(id)) {
                    t.info.url = url.to_string();
                }
            }
            let _ = v.navigate(url);
            let _ = v.set_focus();
        }
        None => {
            // La activa puede estar sin cargar (suspendida o restaurada tras un fallo):
            // se carga ahí la nueva dirección en vez de abrir otra pestaña.
            let suspended_active = {
                let state = app.state::<Shared>();
                let mut b = state.lock().unwrap();
                let id = b.active;
                id.and_then(|id| b.tab_mut(id)).map(|t| {
                    t.info.url = url.to_string();
                    t.info.id
                })
            };
            match suspended_active {
                Some(id) => {
                    let _ = activate(app, id);
                }
                None => {
                    let _ = open_tab(app, Some(url));
                }
            }
        }
    }
}

/// Pestañas de la línea de órdenes: URLs y, opcionalmente, `--active=N` (tras un reinicio).
/// Con `--all-tabs-live` se cargan todas (para comparar memoria con otros navegadores);
/// si no, solo la activa y el resto queda suspendido.
fn startup_tabs(app: &AppHandle) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let all_live = args.iter().any(|a| a == "--all-tabs-live");
    let active: usize = args
        .iter()
        .find_map(|a| a.strip_prefix("--active="))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let urls: Vec<Url> = args
        .iter()
        .filter(|a| !a.starts_with("--"))
        .map(|a| resolve_input(a))
        .collect();
    if urls.is_empty() {
        let crashed = app.state::<Shared>().lock().unwrap().crashed;
        match store::Store::read_session() {
            Some(session) if crashed => restore_session_safe(app, session),
            Some(session) => restore_session(app, session),
            None => {
                let _ = open_tab(app, None);
            }
        }
        return;
    }
    let active = active.min(urls.len() - 1);
    if all_live {
        for url in urls {
            let _ = open_tab(app, Some(url));
        }
        let id = app.state::<Shared>().lock().unwrap().tabs.get(active).map(|t| t.info.id);
        if let Some(id) = id {
            let _ = activate(app, id);
        }
        return;
    }
    for (i, url) in urls.into_iter().enumerate() {
        if i == active {
            let _ = open_tab(app, Some(url));
        } else {
            add_suspended_tab(app, url, None, 1.0);
        }
    }
    move_active_to(app, active);
    push_ui(app);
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
    let env_suspend: Option<u64> = std::env::var("BRISA_SUSPEND_SECS")
        .ok()
        .and_then(|v| v.parse().ok());
    let mut ticks: u64 = 0;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        ticks += 1;

        if ticks % 5 == 0 {
            save_session(&app);
        }

        if ticks % 3 == 1 {
            let mem = rss_mb();
            let state = app.state::<Shared>();
            let changed = {
                let mut b = state.lock().unwrap();
                let changed = b.mem_mb.map(f64::round) != mem.map(f64::round);
                b.mem_mb = mem;
                changed
            };
            if changed {
                push_ui(&app);
            }
        }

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
                let (changed, new_title) = {
                    let state = app2.state::<Shared>();
                    let mut b = state.lock().unwrap();
                    let id = b.active;
                    match id.and_then(|id| b.tab_mut(id)) {
                        Some(t) => {
                            let loading = ready != "complete";
                            let new_title = !title.is_empty() && t.info.title != title;
                            if new_title {
                                t.info.title = title.clone();
                            }
                            let new_loading = t.info.loading != loading;
                            t.info.loading = loading;
                            (new_title || new_loading, new_title.then(|| t.info.url.clone()))
                        }
                        None => (false, None),
                    }
                };
                if let Some(url) = new_title {
                    app2.state::<StoreState>().lock().unwrap().record_title(&url, &title);
                }
                if changed {
                    push_ui(&app2);
                }
            });
        }

        if ticks % 15 != 0 {
            continue;
        }
        let saver = app.state::<Shared>().lock().unwrap().saver;
        let suspend_after = Duration::from_secs(env_suspend.unwrap_or(if saver {
            SAVER_SUSPEND_SECS
        } else {
            DEFAULT_SUSPEND_SECS
        }));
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
async fn navigate(app: AppHandle, input: String) {
    navigate_input(&app, &input);
}

#[tauri::command]
async fn command(app: AppHandle, name: String) {
    run_command(&app, &name);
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
    // En macOS los procesos de WebKit no son hijos directos de Brisa: falta otra forma de medir.
    None
}

fn main() {
    let settings = settings::load();
    // WebKitGTK solo lee esta variable al arrancar: por eso el modo ahorro reinicia.
    #[cfg(target_os = "linux")]
    if settings.saver {
        std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
    }
    let crashed = store::mark_running();
    blocker::seed_exceptions();
    let browser = Browser {
        crashed,
        saver: settings.saver,
        blocker: settings.blocker,
        exceptions: blocker::read_exceptions(),
        ..Default::default()
    };

    tauri::Builder::default()
        .manage(Mutex::new(browser))
        .manage(Mutex::new(store::Store::load()))
        .invoke_handler(tauri::generate_handler![
            ui_ready,
            new_tab,
            select_tab,
            remove_tab,
            navigate,
            command
        ])
        .setup(|app| {
            let window = tauri::window::WindowBuilder::new(app, "main")
                .title("Brisa")
                .inner_size(1200.0, 800.0)
                .min_inner_size(480.0, 320.0)
                .build()?;
            fit_to_monitor(&window);

            // Linux: barra nativa GTK. Ahorra el proceso de WebKit que necesitaba la barra HTML.
            #[cfg(target_os = "linux")]
            {
                native_bar::install(&window, app.handle())?;
                let exceptions = app.state::<Shared>().lock().unwrap().exceptions.clone();
                linux_blocker::compile(app.handle(), blocker::rules_with(&exceptions), false);
            }

            #[cfg(not(target_os = "linux"))]
            {
                let width = window
                    .inner_size()?
                    .to_logical::<f64>(window.scale_factor()?)
                    .width;
                window.add_child(
                    WebviewBuilder::new("ui", WebviewUrl::App("index.html".into())),
                    LogicalPosition::new(0.0, 0.0),
                    LogicalSize::new(width, CHROME_HEIGHT),
                )?;
                let handle = app.handle().clone();
                window.on_window_event(move |e| {
                    if matches!(e, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
                        relayout(&handle);
                    }
                });
            }

            let handle = app.handle().clone();
            window.on_window_event(move |e| {
                if matches!(e, tauri::WindowEvent::CloseRequested { .. }) {
                    save_session(&handle);
                }
            });

            let handle = app.handle().clone();
            std::thread::spawn(move || {
                startup_tabs(&handle);
                handle.state::<Shared>().lock().unwrap().started = true;
            });

            let handle = app.handle().clone();
            std::thread::spawn(move || maintenance_loop(handle));
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error al iniciar Brisa")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                save_session(app);
                store::mark_clean_exit();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{next_zoom, resolve_input};

    #[test]
    fn zoom_por_niveles() {
        assert_eq!(next_zoom(1.0, 1), 1.1);
        assert_eq!(next_zoom(1.0, -1), 0.9);
        assert_eq!(next_zoom(1.25, 0), 1.0);
        assert_eq!(next_zoom(3.0, 1), 3.0);
        assert_eq!(next_zoom(0.5, -1), 0.5);
        assert_eq!(next_zoom(1.05, 1), 1.1);
    }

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
