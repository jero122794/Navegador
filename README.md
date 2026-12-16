# Brisa

Navegador ligero para **Linux y macOS** (Windows funciona, pero no es prioritario). No incluye un motor propio: usa el webview del sistema a través de [Tauri v2](https://v2.tauri.app).

| Sistema | Motor | Herramientas de desarrollo |
|---|---|---|
| Linux | WebKitGTK 4.1 | Web Inspector (Elements, Console, Network, Sources, Timelines, Storage) |
| macOS 10.15+ | WKWebView | Web Inspector de Safari |
| Windows 10/11 | WebView2 | DevTools de Edge |

## Qué hace

- Pestañas, barra de direcciones (dirección o búsqueda en DuckDuckGo), atrás, adelante y recargar.
- **F12** o **Ctrl/Cmd+Shift+I** abren y cierran el inspector de la pestaña activa.
- **Suspensión de pestañas:** una pestaña inactiva durante 5 minutos libera su proceso del motor y se recarga al volver a ella. Se ajusta con `BRISA_SUSPEND_SECS`.
- `target="_blank"` y `window.open` abren una pestaña nueva, no una ventana.
- Contador de memoria real (PSS) en la barra, junto a las pestañas vivas y las suspendidas. De momento solo en Linux.
- **Barra nativa en Linux** (GTK): ahorra el proceso de WebKit que necesitaba la barra HTML. macOS y Windows mantienen la barra HTML, con las mismas funciones.
- **Zoom por pestaña**, por niveles (50 %–300 %), con botones, con el teclado y con Ctrl + rueda. Se conserva cuando la pestaña se suspende y se reabre.
- **Modo ahorro** (botón «Ahorro»), que se recuerda entre sesiones:
  - En todas las plataformas, las pestañas inactivas se suspenden al minuto en lugar de a los 5 minutos.
  - En Linux, además, desactiva la composición por GPU y reduce al mínimo la caché del motor. WebKitGTK solo lee esos ajustes al arrancar, así que Brisa se reinicia: conserva las pestañas y carga solo la activa.

- **Bloqueo de anuncios y rastreadores** (menú «Bloqueo», activado por defecto). De momento solo en Linux:
  - Usa los filtros de contenido nativos de WebKit: las peticiones se cortan antes de salir, sin JavaScript ni coste por página.
  - Lista propia de unos 50 dominios de anuncios y analítica (`src-tauri/src/blocker.rs`). Solo se aplica a peticiones de terceros, así que las webs de esos dominios siguen funcionando.
  - El menú tiene dos opciones: desactivar el bloqueo en general o **permitir anuncios solo en la web actual**. La etiqueta del botón indica el estado de la web activa: «Bloqueo», «Permitido aquí» o «Sin bloqueo».
  - En `~/.config/brisa/` puedes editar dos archivos, con un dominio por línea y `#` para comentarios:
    - `bloqueo-extra.txt`: dominios adicionales que bloquear.
    - `bloqueo-excepciones.txt`: webs donde no se bloquea nada. El menú lo mantiene por ti; una excepción incluye los subdominios. La primera vez se crea con `youtube.com` incluido (ver «Limitaciones conocidas»).

    Si editas los archivos a mano, los cambios se aplican al reiniciar Brisa.

- **Sesión:** al reabrir Brisa vuelven tus pestañas, con su título y zoom. Solo se carga la activa; las demás vuelven suspendidas. Se guarda cada 5 segundos, así que también sobrevive a un cierre inesperado. Si Brisa se cerró por un fallo, la sesión vuelve con **todas** las pestañas sin cargar y un aviso: así, la página que lo tumbó no lo vuelve a tumbar al arrancar. Cada pestaña se carga al abrirla, al recargarla (F5) o al escribir una dirección.
- **Historial y autocompletado:** al escribir en la barra de direcciones se sugieren favoritos y páginas visitadas, ordenados por frecuencia y antigüedad de las visitas. Coincide con el título o con la URL.
- **Favoritos:** estrella en la barra (Ctrl+D) y menú con la lista.
- **Descargas:** van a tu carpeta de Descargas, sin sobrescribir archivos (`informe (1).zip`), y al terminar aparece un aviso con «Abrir carpeta».

Los datos se guardan en `~/.config/brisa/` en archivos de texto: `sesion.json`, `historial.jsonl` y `favoritos.json`. Las funciones de sesión e historial son comunes a todas las plataformas; el autocompletado, la estrella, el menú de favoritos y el aviso de descargas, de momento, solo están en la barra nativa de Linux.

### Atajos

| Acción | Atajo |
|---|---|
| Nueva pestaña / cerrar | Ctrl+T / Ctrl+W |
| Barra de direcciones | Ctrl+L |
| Pestaña siguiente / anterior | Ctrl+Tab / Ctrl+Shift+Tab |
| Recargar | Ctrl+R o F5 |
| Atrás / adelante | Alt+← / Alt+→ |
| Inspector | F12 |
| Añadir o quitar de favoritos | Ctrl+D |
| Acercar / alejar / restablecer zoom | Ctrl++ / Ctrl+− / Ctrl+0, o Ctrl + rueda |

En macOS, Cmd sustituye a Ctrl.

## Compilar

Linux (Debian/Ubuntu):

```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev
```

Para reproducir vídeo (YouTube y similares), WebKitGTK necesita los códecs de GStreamer. Sin ellos, las webs responden «este navegador no puede reproducir este vídeo». Brisa avisa al arrancar si faltan, y el `.deb` los instala como recomendados:

```bash
sudo apt-get install -y gstreamer1.0-plugins-bad gstreamer1.0-libav
```

```bash
cd src-tauri && cargo run --release -- https://example.com
```

macOS: solo necesita las Xcode Command Line Tools y Rust.

Paquetes instalables (`.deb`, `.rpm`, `.AppImage`, `.dmg`): `cargo install tauri-cli --version "^2"` y después `cargo tauri build`. La CI (`.github/workflows/build.yml`) los genera para Linux y macOS en cada push.

## Arquitectura

```
Ventana
 ├─ barra              → Linux: nativa GTK (src-tauri/src/native_bar.rs)
 │                       macOS/Windows: webview "ui" con ui/index.html (la única con acceso IPC)
 └─ webview "tab-N"    → una por pestaña viva; las suspendidas no tienen webview
Núcleo Rust (src-tauri/src/main.rs): estado de pestañas, suspensión, zoom, atajos y medición de memoria
Ajustes (src-tauri/src/settings.rs): ~/.config/brisa/settings.json en Linux
```

**Seguridad:** las páginas web no tienen acceso IPC. Los atajos de teclado dentro de una página navegan a `brisa://cmd/<acción>`, una URL que el núcleo intercepta y cancela. Una web podría disparar esas acciones (abrir o cerrar pestañas, abrir el inspector), pero nada más.

## Medir y comparar

`scripts/medir.sh` abre las mismas webs en Brisa (normal y en modo ahorro), Firefox y Chrome/Chromium, cada uno con un perfil nuevo y vacío. Espera a que carguen y muestra la memoria real (PSS) de cada uno:

```bash
scripts/medir.sh                               # webs por defecto
scripts/medir.sh https://a.com https://b.com   # tus webs
ESPERA=45 NAVEGADORES="brisa firefox" scripts/medir.sh
```

## Mediciones (Linux, release, entorno sin GPU)

Memoria real (PSS) con 1 pestaña sencilla, medida dos veces en cada caso:

| | Memoria | Procesos |
|---|---|---|
| Fase 1 (barra HTML) | 411 MB | 4 |
| Fase 1 con `WEBKIT_DISABLE_COMPOSITING_MODE=1` | 223 MB | 4 |
| **Fase 2: barra nativa** | **304 MB (−26 %)** | 3 |
| **Fase 2: barra nativa + modo ahorro** | **205 MB (−50 %)** | 3 |

Otras cifras: el binario ocupa 4.6 MB, el `.dmg` universal de macOS 3 MB, y cada pestaña suspendida libera unos 110 MB.

Estas cifras salen de una pantalla virtual con renderizado por software, que infla la memoria del motor. Falta medir en hardware real y compararlo con Firefox y Chrome.

## Hoja de ruta

1. ~~Ventana, pestañas, navegación, inspector y suspensión~~
2. ~~Barra nativa GTK, modo ahorro y zoom~~. Pendiente: medición en hardware real y barra nativa AppKit en macOS
3. ~~Bloqueo de anuncios y rastreadores en Linux~~. Excepción por web desde la barra. Pendiente: macOS (WKContentRuleList, con las mismas reglas)
4. ~~Historial, favoritos, descargas y restauración de sesión~~. Pendiente: esas funciones en la barra HTML de macOS, y borrar el historial desde la interfaz

## Limitaciones conocidas

- Linux: sin DRM (Netflix, Spotify Web), y WebRTC depende de cómo la distro compiló WebKitGTK.
- macOS: abrir el inspector desde código usa una API privada, así que no se puede publicar en la App Store.
- En las SPA la URL se sincroniza por sondeo, una vez por segundo.
- **YouTube y el bloqueador:** el bloqueo por dominio no quita los anuncios de vídeo de YouTube, que se sirven desde sus propios dominios. Además, con el bloqueo activo, Brisa se cerraba de forma intermitente en YouTube con WebKitGTK 2.52 (causa sin confirmar: no se reproduce sin acceso a YouTube y Valgrind no detecta errores de memoria en el código de Brisa). Por eso `youtube.com` viene como excepción. Si se quita y Brisa se cierra en YouTube, la sesión se restaura sin cargar páginas.
