//! Disposición de las webviews en Linux.
//!
//! Tauri coloca las webviews hijas en un `GtkFixed` y les da tamaño con `set_size_request`.
//! En GTK eso es un tamaño MÍNIMO: la ventana nunca puede ser más pequeña que la webview.
//! Cada vez que crece, el mínimo sube; no se puede reducir ni, en pantallas pequeñas, mover.
//!
//! Solución: sacar cada webview del `GtkFixed` y meterla en una caja vertical propia.
//! GTK reparte el espacio: barra de altura fija arriba y pestaña activa ocupando el resto.
//! Las pestañas ocultas (`hide`) no ocupan espacio. Con un padre que no es `GtkFixed`,
//! las llamadas de Tauri a `set_position` y `set_size` no tienen efecto.

use gtk::prelude::Cast;
use gtk::prelude::{BoxExt, ContainerExt, WidgetExt};
use tauri::Webview;

const LAYOUT_NAME: &str = "brisa-layout";

/// Mueve la webview a la caja de disposición. `chrome_height` es `Some` para la barra superior.
pub fn adopt(webview: &Webview, chrome_height: Option<i32>) {
    let _ = webview.with_webview(move |pw| {
        let wv: gtk::Widget = pw.inner().upcast();
        let Some(fixed) = wv.parent().and_then(|p| p.downcast::<gtk::Fixed>().ok()) else {
            return; // Ya adoptada.
        };
        let Some(vbox) = fixed.parent().and_then(|p| p.downcast::<gtk::Box>().ok()) else {
            return;
        };
        let layout = find_or_create_layout(&vbox, &fixed);

        fixed.remove(&wv);
        match chrome_height {
            Some(h) => {
                wv.set_size_request(-1, h);
                layout.pack_start(&wv, false, true, 0);
                layout.reorder_child(&wv, 0);
            }
            None => {
                wv.set_size_request(-1, -1);
                layout.pack_start(&wv, true, true, 0);
            }
        }
        wv.show_all();
    });
}

fn find_or_create_layout(vbox: &gtk::Box, fixed: &gtk::Fixed) -> gtk::Box {
    if let Some(existing) = vbox
        .children()
        .into_iter()
        .find(|c| c.widget_name() == LAYOUT_NAME)
        .and_then(|c| c.downcast::<gtk::Box>().ok())
    {
        return existing;
    }
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    layout.set_widget_name(LAYOUT_NAME);
    // El GtkFixed de Tauri queda vacío: que no reclame espacio.
    vbox.set_child_packing(fixed, false, false, 0, gtk::PackType::Start);
    vbox.pack_start(&layout, true, true, 0);
    layout.show();
    layout
}

/// Coloca la barra nativa encima de las webviews, en la misma caja de disposición.
pub fn install_top(vbox: &gtk::Box, widget: &impl gtk::prelude::IsA<gtk::Widget>) {
    let Some(fixed) = vbox
        .children()
        .into_iter()
        .find_map(|c| c.downcast::<gtk::Fixed>().ok())
    else {
        return;
    };
    let layout = find_or_create_layout(vbox, &fixed);
    layout.pack_start(widget, false, true, 0);
    layout.reorder_child(widget, 0);
    widget.show_all();
}

/// Modo ahorro: caché mínima en el motor (sin caché de páginas en memoria).
pub fn set_low_memory(webview: &Webview) {
    let _ = webview.with_webview(|pw| {
        use webkit2gtk::{CacheModel, WebContextExt, WebViewExt};
        if let Some(ctx) = pw.inner().context() {
            ctx.set_cache_model(CacheModel::DocumentViewer);
        }
    });
}
