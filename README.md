# Brisa

Navegador ligero para **Linux y macOS** (Windows funciona, pero no es prioritario). No incluye un motor propio: usa el webview del sistema a través de [Tauri v2](https://v2.tauri.app).

| Sistema | Motor | Herramientas de desarrollo |
|---|---|---|
| Linux | WebKitGTK 4.1 | Web Inspector (Elements, Console, Network, Sources, Timelines, Storage) |
| macOS 10.15+ | WKWebView | Web Inspector de Safari |
| Windows 10/11 | WebView2 | DevTools de Edge |

## Qué hace (fase 1)

- Pestañas, barra de direcciones (dirección o búsqueda en DuckDuckGo), atrás, adelante y recargar.
- **F12** o **Ctrl/Cmd+Shift+I** abren y cierran el inspector de la pestaña activa.
- **Suspensión de pestañas:** una pestaña inactiva durante 5 minutos libera su proceso del motor y se recarga al volver a ella. Se ajusta con `BRISA_SUSPEND_SECS`.
- `target="_blank"` y `window.open` abren una pestaña nueva, no una ventana.
- Contador de memoria real (PSS) en la barra, junto a las pestañas vivas y las suspendidas. De momento solo en Linux.

### Atajos

| Acción | Atajo |
|---|---|
| Nueva pestaña / cerrar | Ctrl+T / Ctrl+W |
| Barra de direcciones | Ctrl+L |
| Pestaña siguiente / anterior | Ctrl+Tab / Ctrl+Shift+Tab |
| Recargar | Ctrl+R o F5 |
| Atrás / adelante | Alt+← / Alt+→ |
| Inspector | F12 |

En macOS, Cmd sustituye a Ctrl.

## Compilar

Linux (Debian/Ubuntu):

```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev
```

```bash
cd src-tauri && cargo run --release -- https://example.com
```

macOS: solo necesita las Xcode Command Line Tools y Rust.

Paquetes instalables (`.deb`, `.rpm`, `.AppImage`, `.dmg`): `cargo install tauri-cli --version "^2"` y después `cargo tauri build`. La CI (`.github/workflows/build.yml`) los genera para Linux y macOS en cada push.

## Arquitectura

```
Ventana
 ├─ webview "ui"       → ui/index.html (pestañas y barra; el único con acceso IPC)
 └─ webview "tab-N"    → una por pestaña viva; las suspendidas no tienen webview
Núcleo Rust (src-tauri/src/main.rs): estado de pestañas, suspensión, atajos y medición de memoria
```

**Seguridad:** las páginas web no tienen acceso IPC. Los atajos de teclado dentro de una página navegan a `brisa://cmd/<acción>`, una URL que el núcleo intercepta y cancela. Una web podría disparar esas acciones (abrir o cerrar pestañas, abrir el inspector), pero nada más.

## Mediciones (Linux, release, entorno sin GPU)

| | Resultado |
|---|---|
| Binario | 4.6 MB |
| Memoria con 1 pestaña sencilla | ~410–435 MB PSS |
| La misma, con `WEBKIT_DISABLE_COMPOSITING_MODE=1` | ~230 MB PSS |
| Ahorro por cada pestaña suspendida | ~110 MB |

Estas cifras salen de una pantalla virtual con renderizado por software, que infla la memoria del motor. Falta medir en hardware real y compararlo con Firefox y Chrome (fase 2).

## Hoja de ruta

1. ~~Ventana, pestañas, navegación, inspector y suspensión~~
2. Medición en hardware real, modo ahorro (sin composición por GPU) y barra nativa GTK/AppKit si la webview de la UI resulta cara
3. Bloqueo de anuncios y trackers (formato de reglas de WebKit, compartido entre Linux y macOS)
4. Historial, favoritos, descargas y restauración de sesión

## Limitaciones conocidas

- Linux: sin DRM (Netflix, Spotify Web), y WebRTC depende de cómo la distro compiló WebKitGTK.
- macOS: abrir el inspector desde código usa una API privada, así que no se puede publicar en la App Store.
- En las SPA la URL se sincroniza por sondeo, una vez por segundo.
