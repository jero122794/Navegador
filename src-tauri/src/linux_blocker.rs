//! Bloqueo de contenido en Linux con los filtros nativos de WebKitGTK
//! (WebKitUserContentFilterStore). Los bindings de Rust no los exponen, así que se usa
//! la capa FFI de webkit2gtk-sys, solo en este archivo.
//!
//! Todo se ejecuta en el hilo principal: la compilación es asíncrona y GLib llama a
//! `on_saved` desde su bucle de eventos, que es ese mismo hilo.

use std::cell::Cell;
use std::ffi::CString;
use std::ptr;

use gtk::glib::translate::{from_glib_full, ToGlibPtr};
use gtk::glib::{self, ffi::gpointer};
use tauri::{AppHandle, Webview};
use webkit2gtk::WebViewExt;
use webkit2gtk_sys as wk;

thread_local! {
    /// Filtro compilado. Nulo hasta que termina la compilación (milisegundos tras arrancar).
    static FILTER: Cell<*mut wk::WebKitUserContentFilter> = const { Cell::new(ptr::null_mut()) };
}

fn store_dir() -> Option<String> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))?;
    let dir = base.join("brisa").join("filtros");
    std::fs::create_dir_all(&dir).ok()?;
    dir.to_str().map(str::to_owned)
}

/// Compila las reglas y las aplica a todas las pestañas al terminar.
/// Con `reload_active`, recarga la pestaña activa para que el cambio se vea.
/// Debe llamarse en el hilo principal.
pub fn compile(app: &AppHandle, rules_json: String, reload_active: bool) {
    let Some(dir) = store_dir().and_then(|d| CString::new(d).ok()) else {
        eprintln!("Brisa: sin directorio de caché, el bloqueo queda desactivado");
        return;
    };
    let id = CString::new("brisa").expect("identificador sin NUL");
    let bytes = glib::Bytes::from_owned(rules_json.into_bytes());
    let data = Box::into_raw(Box::new((app.clone(), reload_active))) as gpointer;
    // SAFETY: punteros válidos durante la llamada; GLib copia el identificador y toma una
    // referencia a los bytes y al almacén mientras dura la operación asíncrona.
    unsafe {
        let store = wk::webkit_user_content_filter_store_new(dir.as_ptr());
        wk::webkit_user_content_filter_store_save(
            store,
            id.as_ptr(),
            bytes.to_glib_none().0,
            ptr::null_mut(),
            Some(on_saved),
            data,
        );
        // La operación en curso mantiene su propia referencia al almacén.
        gobject_sys::g_object_unref(store as *mut gobject_sys::GObject);
    }
}

unsafe extern "C" fn on_saved(
    source: *mut gobject_sys::GObject,
    result: *mut gio_sys::GAsyncResult,
    data: gpointer,
) {
    // SAFETY: `data` es el Box creado en `compile`; se recupera una sola vez.
    let (app, reload_active) = *unsafe { Box::from_raw(data as *mut (AppHandle, bool)) };
    let mut error = ptr::null_mut();
    // SAFETY: `source` es el almacén de la operación y `result` su resultado.
    let filter = unsafe {
        wk::webkit_user_content_filter_store_save_finish(
            source as *mut wk::WebKitUserContentFilterStore,
            result,
            &mut error,
        )
    };
    if filter.is_null() {
        // SAFETY: si no hay filtro, WebKit devuelve un GError del que pasamos a ser dueños.
        let e: glib::Error = unsafe { from_glib_full(error) };
        eprintln!("Brisa: no se pudo compilar el bloqueador: {e}");
        return;
    }
    let old = FILTER.with(|f| f.replace(filter));
    if !old.is_null() {
        // SAFETY: el filtro anterior era nuestro y ya no se usa.
        unsafe { wk::webkit_user_content_filter_unref(old) };
    }
    crate::apply_blocker_to_all(&app);
    if reload_active {
        crate::reload_active(&app);
    }
}

/// Activa o desactiva el bloqueo en una webview. Si el filtro aún no está compilado,
/// no hace nada: `apply_blocker_to_all` lo aplicará al terminar.
pub fn set_enabled(view: &Webview, enabled: bool) {
    let _ = view.with_webview(move |pw| {
        let Some(manager) = pw.inner().user_content_manager() else {
            return;
        };
        let m: *mut wk::WebKitUserContentManager = manager.to_glib_none().0;
        let filter = FILTER.with(Cell::get);
        // SAFETY: `m` es válido mientras vive `manager`; el filtro lo es mientras esté en FILTER.
        unsafe {
            wk::webkit_user_content_manager_remove_all_filters(m);
            if enabled && !filter.is_null() {
                wk::webkit_user_content_manager_add_filter(m, filter);
            }
        }
    });
}
