//! Descargas: van a la carpeta de Descargas del usuario, sin pisar archivos existentes,
//! y al terminar se avisa en la barra (Linux) con un botón para abrir la carpeta.

use std::path::{Path, PathBuf};

use tauri::webview::DownloadEvent;
use tauri::AppHandle;

pub fn downloads_dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(dir) = gtk::glib::user_special_dir(gtk::glib::UserDirectory::Downloads) {
        return dir;
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(|h| PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(std::env::temp_dir)
}

/// Nombre de archivo seguro: sin rutas ni caracteres de control.
fn sanitize(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() {
        "descarga".into()
    } else {
        clean
    }
}

/// `informe.pdf` → `informe (1).pdf` si ya existe, y así sucesivamente.
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("rango infinito")
}

fn file_name(destination: &Path, url: &tauri::Url) -> String {
    destination
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .or_else(|| {
            url.path_segments()
                .and_then(|mut s| s.next_back().map(str::to_owned))
                .filter(|n| !n.is_empty())
        })
        .unwrap_or_else(|| "descarga".into())
}

pub fn handle(app: &AppHandle, event: DownloadEvent<'_>) {
    match event {
        DownloadEvent::Requested { url, destination } => {
            let dir = downloads_dir();
            let _ = std::fs::create_dir_all(&dir);
            *destination = unique_path(&dir, &sanitize(&file_name(destination, &url)));
        }
        DownloadEvent::Finished { url, path, success } => {
            let name = path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| file_name(Path::new(""), &url));
            #[cfg(target_os = "linux")]
            {
                let dir = path
                    .as_ref()
                    .and_then(|p| p.parent().map(Path::to_path_buf))
                    .unwrap_or_else(downloads_dir);
                let _ = app.run_on_main_thread(move || {
                    crate::native_bar::download_finished(&name, &dir, success)
                });
            }
            #[cfg(not(target_os = "linux"))]
            let _ = (app, name, success);
        }
        _ => {}
    }
}

/// Linux: WebKitGTK pregunta qué hacer con cada respuesta y, si nadie responde, la deja en
/// espera: la pestaña se queda cargando y la descarga nunca empieza. Aquí se decide descargar
/// todo lo que el motor no sabe mostrar (zip, ejecutables, documentos de ofimática...).
#[cfg(target_os = "linux")]
pub fn enable(webview: &tauri::Webview) {
    let _ = webview.with_webview(|pw| {
        use webkit2gtk::{PolicyDecisionExt, PolicyDecisionType, ResponsePolicyDecisionExt, WebViewExt};
        use gtk::prelude::Cast;
        pw.inner().connect_decide_policy(|_, decision, kind| {
            if kind != PolicyDecisionType::Response {
                return false;
            }
            match decision.downcast_ref::<webkit2gtk::ResponsePolicyDecision>() {
                Some(r) if !r.is_mime_type_supported() => {
                    decision.download();
                    true
                }
                _ => false,
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nombres_seguros_y_unicos() {
        assert_eq!(sanitize("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize("  "), "descarga");
        let dir = std::env::temp_dir().join(format!("brisa-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.pdf"), b"x").unwrap();
        std::fs::write(dir.join("a (1).pdf"), b"x").unwrap();
        assert_eq!(unique_path(&dir, "a.pdf"), dir.join("a (2).pdf"));
        assert_eq!(unique_path(&dir, "b.pdf"), dir.join("b.pdf"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
