//! Reglas de bloqueo de anuncios y rastreadores en el formato de los filtros de contenido
//! de WebKit: el mismo JSON sirve para WebKitGTK (Linux) y WKContentRuleList (macOS).
//!
//! El motor bloquea las peticiones antes de que salgan: no hay JavaScript ni coste por página.
//! Solo se bloquean peticiones de terceros, para no romper las webs de esos mismos dominios.

use serde_json::json;

/// Lista propia y conservadora: redes de anuncios y analítica de terceros muy extendidas.
/// Se dejan fuera dominios que también sirven funciones legítimas (inicio de sesión, CDNs).
pub const DOMAINS: &[&str] = &[
    // Google: anuncios y analítica
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "google-analytics.com",
    "googletagservices.com",
    "googletagmanager.com",
    "adservice.google.com",
    "app-measurement.com",
    // Redes de anuncios y subastas
    "adnxs.com",
    "adsrvr.org",
    "amazon-adsystem.com",
    "criteo.com",
    "criteo.net",
    "taboola.com",
    "outbrain.com",
    "rubiconproject.com",
    "pubmatic.com",
    "openx.net",
    "casalemedia.com",
    "indexww.com",
    "smartadserver.com",
    "adform.net",
    "teads.tv",
    "3lift.com",
    "sharethrough.com",
    "bidswitch.net",
    "lijit.com",
    "yieldmo.com",
    "mgid.com",
    "revcontent.com",
    "zemanta.com",
    "media.net",
    "popads.net",
    "propellerads.com",
    "exoclick.com",
    // Verificación y medición de anuncios
    "moatads.com",
    "doubleverify.com",
    "adsafeprotected.com",
    "scorecardresearch.com",
    "quantserve.com",
    // Píxeles de redes sociales y analítica de comportamiento
    "ads-twitter.com",
    "ads.linkedin.com",
    "analytics.tiktok.com",
    "bat.bing.com",
    "clarity.ms",
    "hotjar.com",
    "mouseflow.com",
    "crazyegg.com",
    "mc.yandex.ru",
];

/// Un dominio válido para una regla: letras, dígitos, puntos y guiones.
pub fn valid_domain(d: &str) -> bool {
    !d.is_empty()
        && d.len() <= 253
        && d.contains('.')
        && !d.starts_with('.')
        && !d.ends_with('.')
        && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// Expresión que reconoce el dominio y sus subdominios en cualquier URL.
/// Es la forma que aceptan los filtros de WebKit, cuyo dialecto de regex no admite `|`.
fn domain_filter(domain: &str) -> String {
    format!("^[^:]+://+([^:/]+\\.)?{}[/:]", domain.replace('.', "\\."))
}

/// Construye la lista de reglas. `exceptions` son webs donde no se bloquea nada.
pub fn rules_json(extra: &[String], exceptions: &[String]) -> String {
    let mut domains: Vec<String> = DOMAINS.iter().map(|d| d.to_string()).collect();
    domains.extend(extra.iter().cloned());
    domains.retain(|d| valid_domain(d));
    domains.sort();
    domains.dedup();

    let mut rules: Vec<serde_json::Value> = domains
        .iter()
        .map(|d| {
            json!({
                "trigger": { "url-filter": domain_filter(d), "load-type": ["third-party"] },
                "action": { "type": "block" }
            })
        })
        .collect();

    let allowed: Vec<String> = exceptions
        .iter()
        .filter(|d| valid_domain(d))
        .map(|d| format!("*{d}"))
        .collect();
    if !allowed.is_empty() {
        rules.push(json!({
            "trigger": { "url-filter": ".*", "if-domain": allowed },
            "action": { "type": "ignore-previous-rules" }
        }));
    }
    serde_json::Value::Array(rules).to_string()
}

/// Dominios de un archivo de lista: uno por línea, `#` para comentarios.
fn parse_domains(content: &str) -> Vec<String> {
    content
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect()
}

pub fn read_domain_file(name: &str) -> Vec<String> {
    let Some(dir) = crate::settings::config_dir() else {
        return Vec::new();
    };
    std::fs::read_to_string(dir.join(name))
        .map(|s| parse_domains(&s))
        .unwrap_or_default()
}

/// Excepciones con las que empieza Brisa. Se escriben en el archivo la primera vez, así que el
/// usuario puede quitarlas desde el menú «Bloqueo» como cualquier otra.
const DEFAULT_EXCEPTIONS: &str = "\
# Webs donde Brisa no bloquea anuncios. Un dominio por línea; incluye sus subdominios.
#
# youtube.com viene incluido por dos motivos:
# - Sus anuncios de vídeo se sirven desde sus propios dominios: el bloqueo por dominio no los quita.
# - Con el bloqueo activo, Brisa se cerraba de forma intermitente en YouTube (WebKitGTK 2.52).
youtube.com
";

/// Crea el archivo de excepciones con los valores iniciales si aún no existe.
pub fn seed_exceptions() {
    let Some(dir) = crate::settings::config_dir() else {
        return;
    };
    let path = dir.join(EXCEPTIONS_FILE);
    if !path.exists() && std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(path, DEFAULT_EXCEPTIONS);
    }
}

pub const EXCEPTIONS_FILE: &str = "bloqueo-excepciones.txt";

pub fn read_exceptions() -> Vec<String> {
    read_domain_file(EXCEPTIONS_FILE)
}

pub fn rules_with(exceptions: &[String]) -> String {
    rules_json(&read_domain_file("bloqueo-extra.txt"), exceptions)
}

/// La web de una URL, tal como se guarda en las excepciones: el host sin «www.».
pub fn site_of(url: &str) -> Option<String> {
    let host = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    let site = host.strip_prefix("www.").unwrap_or(&host).to_string();
    valid_domain(&site).then_some(site)
}

/// Una web está permitida si ella o un dominio superior está en las excepciones.
pub fn is_allowed(site: &str, exceptions: &[String]) -> bool {
    exceptions
        .iter()
        .any(|e| site == e || site.ends_with(&format!(".{e}")))
}

/// Añade o quita una web del contenido del archivo de excepciones, conservando los comentarios.
fn edit_exceptions(content: &str, site: &str, allow: bool) -> String {
    let mut lines: Vec<String> = content
        .lines()
        .filter(|l| allow || l.split('#').next().unwrap_or("").trim() != site)
        .map(str::to_owned)
        .collect();
    let present = lines.iter().any(|l| l.split('#').next().unwrap_or("").trim() == site);
    if allow && !present {
        if lines.is_empty() {
            lines.push("# Webs donde Brisa no bloquea anuncios. Un dominio por línea.".into());
        }
        lines.push(site.to_owned());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Guarda el cambio en el archivo de excepciones y devuelve la lista resultante.
pub fn set_exception(site: &str, allow: bool) -> std::io::Result<Vec<String>> {
    let Some(dir) = crate::settings::config_dir() else {
        return Ok(read_exceptions());
    };
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(EXCEPTIONS_FILE);
    let content = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(&path, edit_exceptions(&content, site, allow))?;
    Ok(read_exceptions())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reglas_validas_y_de_terceros() {
        let json = rules_json(&["ads.ejemplo.com".into(), "no valido".into()], &[]);
        let rules: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        assert_eq!(rules.len(), DOMAINS.len() + 1);
        assert!(json.contains(r#"ads\\.ejemplo\\.com"#));
        assert!(!json.contains("no valido"));
        assert!(rules.iter().all(|r| r["trigger"]["load-type"][0] == "third-party"));
    }

    #[test]
    fn excepciones_al_final() {
        let json = rules_json(&[], &["periodico.es".into()]);
        let rules: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        let last = rules.last().unwrap();
        assert_eq!(last["action"]["type"], "ignore-previous-rules");
        assert_eq!(last["trigger"]["if-domain"][0], "*periodico.es");
    }

    #[test]
    fn excepciones_iniciales() {
        assert_eq!(parse_domains(DEFAULT_EXCEPTIONS), ["youtube.com"]);
        let site = site_of("https://www.youtube.com/watch?v=x").unwrap();
        assert!(is_allowed(&site, &parse_domains(DEFAULT_EXCEPTIONS)));
        assert!(is_allowed("m.youtube.com", &parse_domains(DEFAULT_EXCEPTIONS)));
        // Quitarla desde el menú conserva los comentarios y deja la lista vacía.
        assert!(parse_domains(&edit_exceptions(DEFAULT_EXCEPTIONS, "youtube.com", false)).is_empty());
    }

    #[test]
    fn web_de_una_url() {
        assert_eq!(site_of("https://www.elpais.com/x?y").as_deref(), Some("elpais.com"));
        assert_eq!(site_of("http://ads.test:8765/").as_deref(), Some("ads.test"));
        assert_eq!(site_of("http://localhost:8765/"), None);
        assert_eq!(site_of("about:blank"), None);
        let exc = vec!["elpais.com".to_string()];
        assert!(is_allowed("elpais.com", &exc));
        assert!(is_allowed("cultura.elpais.com", &exc));
        assert!(!is_allowed("noelpais.com", &exc));
    }

    #[test]
    fn editar_excepciones_conserva_comentarios() {
        let con = edit_exceptions("# mis webs\na.com\n", "b.com", true);
        assert_eq!(con, "# mis webs\na.com\nb.com\n");
        assert_eq!(edit_exceptions(&con, "b.com", true), con);
        assert_eq!(edit_exceptions(&con, "a.com", false), "# mis webs\nb.com\n");
        assert!(edit_exceptions("", "c.com", true).ends_with("c.com\n"));
    }

    #[test]
    fn expresion_por_dominio() {
        assert_eq!(domain_filter("a.b"), r"^[^:]+://+([^:/]+\.)?a\.b[/:]");
        assert!(valid_domain("ads.linkedin.com"));
        assert!(!valid_domain("localhost"));
        assert!(!valid_domain("a.b/c"));
    }
}
