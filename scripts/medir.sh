#!/usr/bin/env bash
# Compara la memoria real (PSS) de Brisa con Firefox y Chrome/Chromium abriendo las mismas webs.
#
# Uso:
#   scripts/medir.sh                      # webs por defecto, 30 s de espera
#   scripts/medir.sh URL1 URL2 ...        # tus webs
#   ESPERA=45 scripts/medir.sh            # más tiempo de carga antes de medir
#   NAVEGADORES="brisa firefox" scripts/medir.sh
#
# Cada navegador arranca con un perfil nuevo y vacío (sin extensiones ni sesión), carga todas
# las pestañas, espera ESPERA segundos y toma 3 muestras separadas 5 s. Se informa la media.
# PSS reparte las páginas compartidas entre procesos: no cuenta dos veces las librerías.

set -u

ESPERA=${ESPERA:-30}
RAIZ=$(cd "$(dirname "$0")/.." && pwd)
BRISA=${BRISA:-$RAIZ/src-tauri/target/release/brisa}

if [ $# -gt 0 ]; then
  URLS=("$@")
else
  URLS=(
    "https://es.wikipedia.org/wiki/Navegador_web"
    "https://www.youtube.com/"
    "https://github.com/jero122794/navegador"
    "https://elpais.com/"
  )
fi

detectar() { for b in "$@"; do command -v "$b" >/dev/null 2>&1 && { command -v "$b"; return; }; done; }
FIREFOX=${FIREFOX:-$(detectar firefox)}
CHROME=${CHROME:-$(detectar google-chrome google-chrome-stable chromium chromium-browser)}
NAVEGADORES=${NAVEGADORES:-"brisa brisa-ahorro firefox chrome"}

if [[ " $NAVEGADORES " == *" brisa"* ]] && [ ! -x "$BRISA" ]; then
  echo "Compilando Brisa en release (solo la primera vez)..."
  (cd "$RAIZ/src-tauri" && cargo build --release -q) || { echo "No se pudo compilar Brisa"; exit 1; }
fi

# Los navegadores de snap no ven /tmp ni carpetas ocultas: el perfil temporal va en $HOME.
TMP=$(mktemp -d "$HOME/brisa-medir.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

# PSS total (kB) y número de procesos de una sesión: el navegador y todos sus procesos hijos.
pss_sesion() {
  local sid=$1 total=0 n=0 ilegibles=0 pid kb
  for pid in $(ps -eo pid=,sid= | awk -v s="$sid" '$2 == s { print $1 }'); do
    kb=$(awk '/^Pss:/ { print $2 }' "/proc/$pid/smaps_rollup" 2>/dev/null)
    if [ -n "$kb" ]; then total=$((total + kb)); n=$((n + 1)); else ilegibles=$((ilegibles + 1)); fi
  done
  echo "$total $n $ilegibles"
}

medir() {
  local nombre=$1; shift
  setsid "$@" >/dev/null 2>&1 &
  local sid=$!
  printf '  %-16s cargando %s s...' "$nombre" "$ESPERA" >&2
  sleep "$ESPERA"
  local suma=0 procs=0 ilegibles=0 i r
  for i in 1 2 3; do
    read -r r procs ilegibles <<<"$(pss_sesion "$sid")"
    suma=$((suma + r))
    [ $i -lt 3 ] && sleep 5
  done
  kill -TERM -- -"$sid" 2>/dev/null; sleep 3; kill -KILL -- -"$sid" 2>/dev/null
  printf '\r\033[K' >&2
  if [ "$procs" -eq 0 ]; then
    printf '%-16s %10s\n' "$nombre" "no arrancó"
    return
  fi
  local nota=""
  [ "$ilegibles" -gt 0 ] && nota="  (sin permiso para leer $ilegibles procesos: la cifra se queda corta)"
  printf '%-16s %7d MB %9d%s\n' "$nombre" $((suma / 3 / 1024)) "$procs" "$nota"
}

echo "Webs (${#URLS[@]}): ${URLS[*]}"
echo "Espera antes de medir: ${ESPERA} s"
echo
printf '%-16s %10s %9s\n' "Navegador" "Memoria" "Procesos"
printf '%-16s %10s %9s\n' "---------" "-------" "--------"

for nav in $NAVEGADORES; do
  case $nav in
    brisa)
      medir "Brisa" env BRISA_SAVER=0 "$BRISA" --all-tabs-live "${URLS[@]}" ;;
    brisa-ahorro)
      medir "Brisa (ahorro)" env BRISA_SAVER=1 WEBKIT_DISABLE_COMPOSITING_MODE=1 "$BRISA" --all-tabs-live "${URLS[@]}" ;;
    firefox)
      if [ -z "$FIREFOX" ]; then printf '%-16s %10s\n' "Firefox" "no instalado"; continue; fi
      mkdir -p "$TMP/firefox"
      cat >"$TMP/firefox/user.js" <<'EOF'
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("startup.homepage_welcome_url", "");
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("browser.sessionstore.resume_from_crash", false);
EOF
      medir "Firefox" "$FIREFOX" --no-remote --new-instance --profile "$TMP/firefox" "${URLS[@]}" ;;
    chrome)
      if [ -z "$CHROME" ]; then printf '%-16s %10s\n' "Chrome" "no instalado"; continue; fi
      medir "Chrome" "$CHROME" --user-data-dir="$TMP/chrome" --no-first-run --no-default-browser-check "${URLS[@]}" ;;
    *) echo "Navegador desconocido: $nav (usa brisa, brisa-ahorro, firefox o chrome)" ;;
  esac
done

echo
echo "Perfiles nuevos, sin extensiones. Webs con sesión (Gmail) no se pueden comparar así."
