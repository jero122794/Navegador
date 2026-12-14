//! Barra nativa GTK para Linux: pestañas, navegación, dirección, zoom, modo ahorro e inspector.
//!
//! Sustituye a la barra HTML, que necesitaba su propio proceso de WebKit.
//! Los widgets viven en el hilo principal (GTK no es Send): se guardan en un thread_local
//! y el núcleo los actualiza con `update`, siempre a través de `run_on_main_thread`.
//! Las acciones del usuario se ejecutan en un hilo aparte, igual que los comandos
//! que llegan desde las páginas, para no reentrar en GTK ni en el Mutex del estado.

use std::cell::{Cell, RefCell};

use gtk::gdk;
use gtk::glib::Propagation;
use gtk::pango::EllipsizeMode;
use gtk::prelude::*;
use tauri::AppHandle;

use crate::{Snapshot, TabInfo};

const CSS: &str = r#"
.brisa-bar { border-bottom: 1px solid alpha(@theme_fg_color, 0.15); }
.brisa-tabs { padding: 4px 4px 0 4px; }
.brisa-tab { border-radius: 6px 6px 0 0; padding: 0 2px; }
.brisa-tab.active { background-color: @theme_base_color; }
.brisa-tab.suspended label { font-style: italic; color: alpha(@theme_fg_color, 0.55); }
.brisa-tab button { padding: 2px 6px; min-height: 0; }
.brisa-nav { padding: 4px 6px; background-color: @theme_base_color; }
.brisa-mem { color: alpha(@theme_fg_color, 0.6); margin: 0 6px; }
"#;

struct Bar {
    tabs_box: gtk::Box,
    address: gtk::Entry,
    zoom: gtk::Button,
    saver: gtk::ToggleButton,
    blocker: gtk::MenuButton,
    blocker_label: gtk::Label,
    blocker_global: gtk::CheckButton,
    blocker_site: gtk::CheckButton,
    mem: gtk::Label,
    window: gtk::ApplicationWindow,
    last_tabs: Vec<TabInfo>,
    last_active: Option<u32>,
}

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    /// Activo mientras `update` cambia widgets: sus señales no deben disparar acciones.
    static UPDATING: Cell<bool> = const { Cell::new(false) };
}

/// Ejecuta una acción del navegador fuera del hilo de GTK.
fn spawn(app: &AppHandle, f: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    std::thread::spawn(move || f(&app));
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
    b.set_relief(gtk::ReliefStyle::None);
    b.set_tooltip_text(Some(tooltip));
    b.set_focus_on_click(false);
    b
}

fn command_button(app: &AppHandle, icon: &str, tooltip: &str, cmd: &'static str) -> gtk::Button {
    let b = icon_button(icon, tooltip);
    let app = app.clone();
    b.connect_clicked(move |_| spawn(&app, move |a| crate::run_command(a, cmd)));
    b
}

pub fn install(window: &tauri::Window, app: &AppHandle) -> tauri::Result<()> {
    let vbox = window.default_vbox()?;
    let gtk_window = window.gtk_window()?;

    let provider = gtk::CssProvider::new();
    if provider.load_from_data(CSS.as_bytes()).is_ok() {
        if let Some(screen) = gdk::Screen::default() {
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    root.style_context().add_class("brisa-bar");

    // Fila 1: pestañas + nueva pestaña.
    let tabs_row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    tabs_row.style_context().add_class("brisa-tabs");
    let tabs_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroller.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    scroller.set_propagate_natural_height(true);
    scroller.add(&tabs_box);
    tabs_row.pack_start(&scroller, true, true, 0);
    let add = command_button(app, "list-add-symbolic", "Nueva pestaña (Ctrl+T)", "new-tab");
    tabs_row.pack_start(&add, false, false, 0);
    root.pack_start(&tabs_row, false, true, 0);

    // Fila 2: navegación, dirección, zoom, ahorro, memoria, inspector.
    let nav = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    nav.style_context().add_class("brisa-nav");
    nav.pack_start(&command_button(app, "go-previous-symbolic", "Atrás (Alt+←)", "back"), false, false, 0);
    nav.pack_start(&command_button(app, "go-next-symbolic", "Adelante (Alt+→)", "forward"), false, false, 0);
    nav.pack_start(&command_button(app, "view-refresh-symbolic", "Recargar (Ctrl+R)", "reload"), false, false, 0);

    let address = gtk::Entry::new();
    address.set_placeholder_text(Some("Busca o escribe una dirección"));
    address.set_hexpand(true);
    {
        let app = app.clone();
        address.connect_activate(move |e| {
            let text = e.text().to_string();
            spawn(&app, move |a| crate::navigate_input(a, &text));
        });
    }
    address.connect_key_press_event(|e, ev| {
        if ev.keyval() == gdk::keys::constants::Escape {
            e.set_text(&e.widget_name()); // widget_name guarda la URL actual
            e.set_position(-1);
            return Propagation::Stop;
        }
        Propagation::Proceed
    });
    nav.pack_start(&address, true, true, 4);

    nav.pack_start(&command_button(app, "zoom-out-symbolic", "Alejar (Ctrl+−)", "zoom-out"), false, false, 0);
    let zoom = gtk::Button::with_label("100 %");
    zoom.set_relief(gtk::ReliefStyle::None);
    zoom.set_tooltip_text(Some("Restablecer zoom (Ctrl+0)"));
    zoom.set_focus_on_click(false);
    {
        let app = app.clone();
        zoom.connect_clicked(move |_| spawn(&app, |a| crate::run_command(a, "zoom-reset")));
    }
    nav.pack_start(&zoom, false, false, 0);
    nav.pack_start(&command_button(app, "zoom-in-symbolic", "Acercar (Ctrl++)", "zoom-in"), false, false, 0);

    let saver = gtk::ToggleButton::with_label("Ahorro");
    saver.set_relief(gtk::ReliefStyle::None);
    saver.set_focus_on_click(false);
    saver.set_tooltip_text(Some(
        "Modo ahorro: sin aceleración gráfica, caché mínima y pestañas suspendidas al minuto. \
         Para aplicarlo, Brisa se reinicia y conserva las pestañas.",
    ));
    {
        let app = app.clone();
        saver.connect_toggled(move |t| {
            if UPDATING.with(Cell::get) {
                return;
            }
            let enable = t.is_active();
            if confirm_restart(enable) {
                spawn(&app, move |a| crate::set_saver(a, enable));
            } else {
                UPDATING.with(|u| u.set(true));
                t.set_active(!enable);
                UPDATING.with(|u| u.set(false));
            }
        });
    }
    nav.pack_start(&saver, false, false, 0);

    // Bloqueo: botón con menú. Global y excepción para la web actual.
    let blocker = gtk::MenuButton::new();
    blocker.set_relief(gtk::ReliefStyle::None);
    blocker.set_focus_on_click(false);
    blocker.set_tooltip_text(Some("Bloqueo de anuncios y rastreadores"));
    let blocker_label = gtk::Label::new(Some("Bloqueo"));
    blocker.add(&blocker_label);

    let menu = gtk::Box::new(gtk::Orientation::Vertical, 6);
    menu.set_border_width(12);
    let blocker_global = gtk::CheckButton::with_label("Bloquear anuncios y rastreadores");
    let blocker_site = gtk::CheckButton::with_label("Permitir anuncios en esta web");
    let hint = gtk::Label::new(Some("Al cambiar una opción, la pestaña se recarga."));
    hint.style_context().add_class("dim-label");
    hint.set_xalign(0.0);
    menu.pack_start(&blocker_global, false, false, 0);
    menu.pack_start(&blocker_site, false, false, 0);
    menu.pack_start(&hint, false, false, 0);
    menu.show_all();
    let popover = gtk::Popover::new(Some(&blocker));
    popover.add(&menu);
    blocker.set_popover(Some(&popover));
    {
        let app = app.clone();
        blocker_global.connect_toggled(move |t| {
            if UPDATING.with(Cell::get) {
                return;
            }
            let enable = t.is_active();
            spawn(&app, move |a| crate::set_blocker(a, enable));
        });
    }
    {
        let app = app.clone();
        blocker_site.connect_toggled(move |_| {
            if UPDATING.with(Cell::get) {
                return;
            }
            spawn(&app, |a| crate::run_command(a, "toggle-site-exception"));
        });
    }
    nav.pack_start(&blocker, false, false, 0);

    let mem = gtk::Label::new(None);
    mem.style_context().add_class("brisa-mem");
    mem.set_tooltip_text(Some("Memoria real de Brisa · pestañas activas / suspendidas"));
    nav.pack_start(&mem, false, false, 0);
    nav.pack_start(
        &command_button(app, "utilities-terminal-symbolic", "Herramientas de desarrollo (F12)", "devtools"),
        false,
        false,
        0,
    );
    root.pack_start(&nav, false, true, 0);

    if video_codecs_missing() {
        root.pack_start(&codecs_warning(), false, true, 0);
    }

    crate::linux_layout::install_top(&vbox, &root);

    // Atajos: el manejador de la ventana se ejecuta antes que el de la webview con el foco,
    // así funcionan igual en la barra y en la página.
    {
        let app = app.clone();
        gtk_window.connect_key_press_event(move |_, ev| match shortcut(ev) {
            Some("focus-address") => {
                focus_address();
                Propagation::Stop
            }
            Some(cmd) => {
                spawn(&app, move |a| crate::run_command(a, cmd));
                Propagation::Stop
            }
            None => Propagation::Proceed,
        });
    }

    BAR.with(|b| {
        *b.borrow_mut() = Some(Bar {
            tabs_box,
            address,
            zoom,
            saver,
            blocker,
            blocker_label,
            blocker_global,
            blocker_site,
            mem,
            window: gtk_window,
            last_tabs: Vec::new(),
            last_active: None,
        })
    });
    Ok(())
}

fn shortcut(ev: &gdk::EventKey) -> Option<&'static str> {
    use gdk::keys::constants as k;
    let state = ev.state();
    let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
    let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
    let alt = state.contains(gdk::ModifierType::MOD1_MASK);
    let key = ev.keyval();
    Some(match () {
        _ if key == k::F12 || (ctrl && shift && (key == k::I || key == k::i)) => "devtools",
        _ if key == k::F5 || (ctrl && (key == k::r || key == k::R)) => "reload",
        _ if alt && key == k::Left => "back",
        _ if alt && key == k::Right => "forward",
        _ if ctrl && key == k::ISO_Left_Tab => "prev-tab",
        _ if ctrl && key == k::Tab => {
            if shift {
                "prev-tab"
            } else {
                "next-tab"
            }
        }
        _ if !ctrl => return None,
        _ if key == k::t => "new-tab",
        _ if key == k::w => "close-tab",
        _ if key == k::l => "focus-address",
        _ if key == k::plus || key == k::equal || key == k::KP_Add => "zoom-in",
        _ if key == k::minus || key == k::KP_Subtract => "zoom-out",
        _ if key == k::_0 || key == k::KP_0 => "zoom-reset",
        _ => return None,
    })
}

fn confirm_restart(enable: bool) -> bool {
    let parent = BAR.with(|b| b.borrow().as_ref().map(|b| b.window.clone()));
    let text = if enable {
        "¿Reiniciar Brisa en modo ahorro?"
    } else {
        "¿Reiniciar Brisa sin modo ahorro?"
    };
    let dialog = gtk::MessageDialog::new(
        parent.as_ref(),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        text,
    );
    dialog.set_secondary_text(Some(
        "Las pestañas se conservan, pero las páginas se recargarán: se perderá lo que no hayas guardado en ellas.",
    ));
    dialog.add_button("Cancelar", gtk::ResponseType::Cancel);
    dialog.add_button("Reiniciar", gtk::ResponseType::Accept);
    dialog.set_default_response(gtk::ResponseType::Accept);
    let accepted = dialog.run() == gtk::ResponseType::Accept;
    dialog.close();
    accepted
}

pub fn focus_address() {
    BAR.with(|b| {
        if let Some(bar) = b.borrow().as_ref() {
            bar.address.grab_focus();
            bar.address.select_region(0, -1);
        }
    });
}

pub fn update(app: &AppHandle, snap: &Snapshot) {
    UPDATING.with(|u| u.set(true));
    BAR.with(|b| {
        let mut b = b.borrow_mut();
        let Some(bar) = b.as_mut() else {
            return;
        };
        if bar.last_tabs != snap.tabs || bar.last_active != snap.active {
            rebuild_tabs(app, bar, snap);
            bar.last_tabs = snap.tabs.clone();
            bar.last_active = snap.active;
        }
        let current = snap.tabs.iter().find(|t| Some(t.id) == snap.active);
        let url = current.map(|t| display_url(&t.url)).unwrap_or_default();
        bar.address.set_widget_name(&url);
        if !bar.address.has_focus() && bar.address.text() != url {
            bar.address.set_text(&url);
        }
        bar.window.set_title(&match current {
            Some(t) if !t.title.is_empty() => format!("{} — Brisa", t.title),
            _ => "Brisa".into(),
        });
        bar.zoom.set_label(&format!("{} %", (snap.zoom * 100.0).round()));
        bar.saver.set_active(snap.saver);
        bar.blocker_global.set_active(snap.blocker);
        bar.blocker_site.set_active(snap.site_allowed);
        bar.blocker_site.set_sensitive(snap.blocker && snap.site.is_some());
        bar.blocker_site.set_label(&match &snap.site {
            Some(site) => format!("Permitir anuncios en {site}"),
            None => "Permitir anuncios en esta web".into(),
        });
        let (text, tip) = match (snap.blocker, snap.site_allowed, &snap.site) {
            (false, _, _) => ("Sin bloqueo", "El bloqueo de anuncios está desactivado".to_string()),
            (true, true, Some(site)) => ("Permitido aquí", format!("Anuncios permitidos en {site}")),
            _ => ("Bloqueo", "Bloqueando anuncios y rastreadores de terceros".to_string()),
        };
        bar.blocker_label.set_text(text);
        bar.blocker.set_tooltip_text(Some(&tip));
        let mem = snap.mem_mb.map(|m| format!("{m:.0} MB · ")).unwrap_or_default();
        bar.mem.set_text(&format!("{mem}{}/{}", snap.live, snap.suspended));
    });
    UPDATING.with(|u| u.set(false));
}

/// La portada de búsqueda se muestra como barra vacía, lista para escribir.
fn display_url(url: &str) -> String {
    if url == crate::HOME_URL {
        String::new()
    } else {
        url.to_string()
    }
}

fn rebuild_tabs(app: &AppHandle, bar: &Bar, snap: &Snapshot) {
    for child in bar.tabs_box.children() {
        bar.tabs_box.remove(&child);
    }
    for t in &snap.tabs {
        let active = Some(t.id) == snap.active;
        let tab = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let ctx = tab.style_context();
        ctx.add_class("brisa-tab");
        if active {
            ctx.add_class("active");
        }
        if t.suspended {
            ctx.add_class("suspended");
        }

        let title = if t.title.is_empty() { t.url.clone() } else { t.title.clone() };
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        if t.loading {
            let spinner = gtk::Spinner::new();
            spinner.start();
            inner.pack_start(&spinner, false, false, 0);
        }
        let label = gtk::Label::new(Some(&title));
        label.set_ellipsize(EllipsizeMode::End);
        label.set_max_width_chars(22);
        label.set_width_chars(8);
        label.set_xalign(0.0);
        inner.pack_start(&label, true, true, 0);

        let select = gtk::Button::new();
        select.set_relief(gtk::ReliefStyle::None);
        select.set_focus_on_click(false);
        select.add(&inner);
        select.set_tooltip_text(Some(&if t.suspended {
            format!("{title}\nSuspendida para ahorrar memoria: se recarga al abrirla")
        } else {
            title.clone()
        }));
        let id = t.id;
        {
            let app = app.clone();
            select.connect_clicked(move |_| {
                spawn(&app, move |a| {
                    let _ = crate::activate(a, id);
                })
            });
        }
        {
            let app = app.clone();
            select.connect_button_press_event(move |_, ev| {
                if ev.button() == 2 {
                    spawn(&app, move |a| {
                        let _ = crate::close_tab(a, id);
                    });
                    return Propagation::Stop;
                }
                Propagation::Proceed
            });
        }
        tab.pack_start(&select, true, true, 0);

        let close = icon_button("window-close-symbolic", "Cerrar pestaña (Ctrl+W)");
        {
            let app = app.clone();
            close.connect_clicked(move |_| {
                spawn(&app, move |a| {
                    let _ = crate::close_tab(a, id);
                })
            });
        }
        tab.pack_start(&close, false, false, 0);
        bar.tabs_box.pack_start(&tab, false, false, 0);
    }
    bar.tabs_box.show_all();
}

const CODECS_CMD: &str = "sudo apt install gstreamer1.0-plugins-bad gstreamer1.0-libav";

/// WebKitGTK reproduce vídeo con GStreamer. Sin los parsers de plugins-bad (Opus) ni libav
/// (H.264, AAC), YouTube y muchas webs responden "este navegador no puede reproducir el vídeo".
fn video_codecs_missing() -> bool {
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("GST_PLUGIN_SYSTEM_PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    dirs.extend(
        [
            "/usr/lib/x86_64-linux-gnu/gstreamer-1.0",
            "/usr/lib/aarch64-linux-gnu/gstreamer-1.0",
            "/usr/lib64/gstreamer-1.0",
            "/usr/lib/gstreamer-1.0",
        ]
        .map(std::path::PathBuf::from),
    );
    let has = |file: &str| dirs.iter().any(|d| d.join(file).exists());
    // Si no se encuentra ningún directorio de GStreamer, no se avisa: mejor callar que acertar mal.
    if !dirs.iter().any(|d| d.is_dir()) {
        return false;
    }
    !(has("libgstopusparse.so") && has("libgstlibav.so"))
}

fn codecs_warning() -> gtk::InfoBar {
    let bar = gtk::InfoBar::new();
    bar.set_message_type(gtk::MessageType::Warning);
    bar.set_show_close_button(true);
    let text = gtk::Label::new(None);
    text.set_markup(&format!(
        "Faltan códecs de vídeo: YouTube y otras webs no podrán reproducir vídeos. \
         Para instalarlos, ejecuta <tt>{CODECS_CMD}</tt> (o el equivalente de tu distribución) y reinicia Brisa."
    ));
    text.set_line_wrap(true);
    text.set_xalign(0.0);
    text.set_selectable(true);
    bar.content_area().add(&text);
    if let Some(copy) = bar.add_button("Copiar comando", gtk::ResponseType::Apply) {
        copy.set_tooltip_text(Some(CODECS_CMD));
    }
    bar.connect_response(|bar, response| {
        if response == gtk::ResponseType::Apply {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(CODECS_CMD);
        } else {
            bar.hide();
        }
    });
    bar
}
