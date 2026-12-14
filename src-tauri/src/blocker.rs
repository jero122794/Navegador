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

/// Lee un archivo de dominios: uno por línea, `#` para comentarios.
pub fn read_domain_file(name: &str) -> Vec<String> {
    let Some(dir) = crate::settings::config_dir() else {
        return Vec::new();
    };
    std::fs::read_to_string(dir.join(name))
        .map(|s| {
            s.lines()
                .map(|l| l.split('#').next().unwrap_or("").trim().to_ascii_lowercase())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn current_rules() -> String {
    rules_json(
        &read_domain_file("bloqueo-extra.txt"),
        &read_domain_file("bloqueo-excepciones.txt"),
    )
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
    fn expresion_por_dominio() {
        assert_eq!(domain_filter("a.b"), r"^[^:]+://+([^:/]+\.)?a\.b[/:]");
        assert!(valid_domain("ads.linkedin.com"));
        assert!(!valid_domain("localhost"));
        assert!(!valid_domain("a.b/c"));
    }
}
