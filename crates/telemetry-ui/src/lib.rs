//! Static assets of the web UI, looked up by exact request path.

const INDEX: &[u8] = include_bytes!("../assets/index.html");
const CSS: &[u8] = include_bytes!("../assets/app.css");
const JS: &[u8] = include_bytes!("../assets/app.js");
const FAVICON: &[u8] = include_bytes!("../assets/favicon.svg");
const TRACES_JS: &[u8] = include_bytes!("../assets/traces.js");
const TRACES_CSS: &[u8] = include_bytes!("../assets/traces.css");
const METRICS_JS: &[u8] = include_bytes!("../assets/metrics.js");
const CHARTS_JS: &[u8] = include_bytes!("../assets/charts.js");
const DASHBOARDS_JS: &[u8] = include_bytes!("../assets/dashboards.js");
const DASHBOARDS_CSS: &[u8] = include_bytes!("../assets/dashboards.css");
const UPLOT: &[u8] = include_bytes!("../assets/uplot.js");

/// Returns the body and content type for an allowed path, `None` otherwise.
#[must_use]
pub fn asset(path: &str) -> Option<(&'static [u8], &'static str)> {
    match path {
        "/" | "/metrics" | "/traces" | "/dashboards" => Some((INDEX, "text/html; charset=utf-8")),
        "/app.css" => Some((CSS, "text/css; charset=utf-8")),
        "/app.js" => Some((JS, "text/javascript; charset=utf-8")),
        "/traces.js" => Some((TRACES_JS, "text/javascript; charset=utf-8")),
        "/traces.css" => Some((TRACES_CSS, "text/css; charset=utf-8")),
        "/metrics.js" => Some((METRICS_JS, "text/javascript; charset=utf-8")),
        "/charts.js" => Some((CHARTS_JS, "text/javascript; charset=utf-8")),
        "/dashboards.js" => Some((DASHBOARDS_JS, "text/javascript; charset=utf-8")),
        "/dashboards.css" => Some((DASHBOARDS_CSS, "text/css; charset=utf-8")),
        "/uplot.js" => Some((UPLOT, "text/javascript; charset=utf-8")),
        "/favicon.svg" => Some((FAVICON, "image/svg+xml")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_paths_return_content() {
        for (path, ct) in [
            ("/", "text/html; charset=utf-8"),
            ("/metrics", "text/html; charset=utf-8"),
            ("/traces", "text/html; charset=utf-8"),
            ("/dashboards", "text/html; charset=utf-8"),
            ("/app.css", "text/css; charset=utf-8"),
            ("/app.js", "text/javascript; charset=utf-8"),
            ("/traces.js", "text/javascript; charset=utf-8"),
            ("/traces.css", "text/css; charset=utf-8"),
            ("/metrics.js", "text/javascript; charset=utf-8"),
            ("/charts.js", "text/javascript; charset=utf-8"),
            ("/dashboards.js", "text/javascript; charset=utf-8"),
            ("/dashboards.css", "text/css; charset=utf-8"),
            ("/uplot.js", "text/javascript; charset=utf-8"),
            ("/favicon.svg", "image/svg+xml"),
        ] {
            let (body, got) = asset(path).unwrap();
            assert_eq!(got, ct);
            assert!(!body.is_empty());
        }
    }

    #[test]
    fn other_paths_are_rejected() {
        for path in [
            "/index.html",
            "/../Cargo.toml",
            "/app.js?x",
            "",
            "/metrics/",
            "/traces/",
            "/traces.html",
            "/dashboards/",
            "/dashboards.html",
            "/uplot.min.js",
        ] {
            assert!(asset(path).is_none(), "{path}");
        }
    }

    #[test]
    fn assets_reference_no_external_host() {
        for body in [
            INDEX,
            CSS,
            JS,
            METRICS_JS,
            CHARTS_JS,
            TRACES_JS,
            TRACES_CSS,
            DASHBOARDS_JS,
            DASHBOARDS_CSS,
            FAVICON,
            UPLOT,
        ] {
            // A standalone SVG needs its xmlns, which is a name and not a request.
            let text = String::from_utf8_lossy(body)
                .to_lowercase()
                .replace("http://www.w3.org/2000/svg", "");
            for needle in ["http:", "https:", "ws:", "wss:", "\"//", "'//", "(//"] {
                assert!(!text.contains(needle), "found {needle}");
            }
        }
    }

    #[test]
    fn assets_have_no_em_dash() {
        for body in [
            INDEX,
            CSS,
            JS,
            METRICS_JS,
            CHARTS_JS,
            TRACES_JS,
            TRACES_CSS,
            DASHBOARDS_JS,
            DASHBOARDS_CSS,
            FAVICON,
        ] {
            assert!(!String::from_utf8_lossy(body).contains('\u{2014}'));
        }
    }

    #[test]
    fn script_uses_no_html_parsing_sink() {
        for body in [JS, METRICS_JS, CHARTS_JS, TRACES_JS, DASHBOARDS_JS, UPLOT] {
            let script = String::from_utf8_lossy(body);
            for sink in [
                "innerHTML",
                "outerHTML",
                "insertAdjacentHTML",
                "document.write",
                "eval(",
                "new Function",
            ] {
                assert!(!script.contains(sink), "found {sink}");
            }
        }
    }

    #[test]
    fn assets_use_no_inline_style() {
        for body in [
            INDEX,
            CSS,
            JS,
            METRICS_JS,
            CHARTS_JS,
            TRACES_JS,
            TRACES_CSS,
            DASHBOARDS_JS,
            DASHBOARDS_CSS,
        ] {
            let text = String::from_utf8_lossy(body);
            assert!(!text.contains("style=") && !text.contains("setAttribute(\"style\""));
        }
    }

    #[test]
    fn assets_stay_within_budget() {
        assert!(INDEX.len() + CSS.len() + JS.len() + FAVICON.len() < 60 * 1024);
        assert!(TRACES_JS.len() + TRACES_CSS.len() < 40 * 1024);
        assert!(METRICS_JS.len() < 20 * 1024);
        assert!(CHARTS_JS.len() < 12 * 1024);
        assert!(DASHBOARDS_JS.len() + DASHBOARDS_CSS.len() < 32 * 1024);
        assert!(UPLOT.len() < 56 * 1024);
        assert!(UPLOT.starts_with(b"/*! uPlot 1.6.32"));
    }
}
