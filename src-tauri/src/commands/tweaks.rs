//! Site tweaks (M6-2): per-host CSS ported VERBATIM from upstream
//! Electron `src/ipc/siteTweaks.js` (`SITE_RULES`, `onlyElementCss`,
//! `hideCss`, `findRule`), applied in the player child webview and the
//! PiP (pop-out) webview. Upstream attach points: `index.js:565`
//! `siteTweaks.attach(wc)` for every player-session webContents and
//! `index.js:741` `siteTweaks.attach(pipWindow.webContents)` for PiP.
//! Upstream has NO settings toggle for this (verified: no tweak/siteCss
//! surface in upstream `src/pages/SettingsPage.jsx`); the rules are
//! unconditional, exactly as here.
//!
//! Origin deviation (accepted): Electron inserts the CSS with
//! `insertCSS(css, { cssOrigin: "user" })`, whose `!important` user-origin
//! rules beat the site's own `!important` author rules regardless of
//! specificity. Tauri/wry has no user-origin insertCSS, so the drains
//! eval an idempotent snippet (see `apply_js`) that maintains an
//! author-origin `<style id="__sb_tweaks">` appended late in
//! `document.head`: our rules are all `!important` and, at equal
//! specificity, later order wins. A site `!important` rule with higher
//! specificity could still win; that is accepted and matches how
//! `hideCss` is used upstream for these hosts.
//!
//! Attach-equivalent: upstream re-inserts on main-frame
//! `did-frame-navigate`, `dom-ready`, and `did-navigate-in-page`.
//! Here the player/PiP drains re-assert the snippet every drain cycle
//! (player 2s / PiP 500ms) after the existing page-load Finished gate,
//! keyed on the last Finished main-frame URL tracked in
//! `PlayerState`/`PipState`. SPA in-page route changes keep the same
//! document (and its `<style>`), and the per-cycle re-assert also
//! recreates the style if site JS removes it; cross-host SPA moves are
//! impossible in one document, and the rules are host-based, so a
//! pushState path change cannot change the desired CSS.

use serde_json::Value;
use std::sync::OnceLock;

/// HTML id of the maintained style element (snippet + tests pin this).
pub const STYLE_ID: &str = "__sb_tweaks";

// Builds the CSS that hides the whole page except `selector`, which then
// fills the entire view on a black background. Template (including the
// leading newline and trailing two-space indent) mirrors upstream
// `onlyElementCss` byte for byte.
pub fn only_element_css(selector: &str) -> String {
    let mut css = String::new();
    css.push_str(
        "\n    html, body {\n      overflow: hidden !important;\n      background: #000 !important;\n    }\n    /* Hide everything ... */\n    body * {\n      visibility: hidden !important;\n    }\n    /* ... except the target element and its content */\n    ",
    );
    css.push_str(selector);
    css.push_str(",\n    ");
    css.push_str(selector);
    css.push_str(" * {\n      visibility: visible !important;\n    }\n    /* Let the target fill the whole view */\n    ");
    css.push_str(selector);
    css.push_str(" {\n      position: fixed !important;\n      inset: 0 !important;\n      width: 100vw !important;\n      height: 100vh !important;\n      max-width: none !important;\n      margin: 0 !important;\n      z-index: 2147483647 !important;\n      background: #000 !important;\n      overflow: auto !important;\n    }\n  ");
    css
}

// Builds the CSS that simply hides the given selectors (upstream
// `hideCss(...selectors)`: join with ",\n", then the declaration block).
pub fn hide_css(selectors: &[&str]) -> String {
    format!("{} {{ display: none !important; }}", selectors.join(",\n"))
}

pub struct SiteRule {
    pub hosts: &'static [&'static str],
    pub css: String,
}

static SITE_RULES: OnceLock<Vec<SiteRule>> = OnceLock::new();

/// The ported rule table, in upstream order. `hosts` matches the
/// hostname itself and all its subdomains.
pub fn site_rules() -> &'static [SiteRule] {
    SITE_RULES.get_or_init(|| {
        vec![
            SiteRule {
                // KinoHub: player picker + player only
                hosts: &["on.kinohub.vip"],
                css: only_element_css("section.player_section"),
            },
            SiteRule {
                hosts: &["aether.ist"],
                css: hide_css(&[
                    "div:has(> .top-content)",
                    // top bar
                    ".top-content",
                    // Episode selector
                    "[id=\"__overlayRouter::episodes\"]",
                    "[id=\"__overlayRouter::episodes\"] + button",
                    // Back to home button
                    "a.tabbable[class*=\"cancelHover\"]",
                    // Skip to next episode button
                    "button.tabbable.p-2.rounded-full:has(> span.text-xl > svg[width=\"18\"][height=\"18\"])",
                ]),
            },
            // try to remove popup ads (doesnt really work)
            SiteRule {
                hosts: &["vidnest.fun"],
                css: hide_css(&[".popup-selector", "#overlay-id"]),
            },
            SiteRule {
                hosts: &["frembed.uno"],
                css: hide_css(&[".popup-selector"]),
            },
        ]
    })
}

/// Upstream `findRule(url)`: parse the URL (invalid -> None), then the
/// first rule whose host equals the hostname or is a dot-suffix of it.
/// The URL parser lowercases scheme and host, matching JS `new URL`.
pub fn find_rule(url: &str) -> Option<&'static SiteRule> {
    let parsed = tauri::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    site_rules().iter().find(|rule| {
        rule.hosts
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
    })
}

/// Desired CSS for a URL, if a rule matches. (The drains go through
/// `tweaks_apply_js_for_url`; this is the direct query API.)
#[allow(dead_code)]
pub fn tweaks_css_for_url(url: &str) -> Option<String> {
    find_rule(url).map(|rule| rule.css.clone())
}

/// Parsed hostname for diagnostics (parser-lowercased); None if the URL
/// is invalid or host-less.
pub fn hostname_of(url: &str) -> Option<String> {
    tauri::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
}

/// Dot-suffix host match between a finished host and an anchor host:
/// exact, finished is a subdomain of the anchor, or the anchor is a
/// subdomain of finished (www -> apex redirects). The leading dot in
/// the suffix checks is what rejects suffix attacks
/// (`evilaether.ist` vs `aether.ist`, `aether.ist.evil.com`).
fn host_matches_anchor(finished_host: &str, anchor: &str) -> bool {
    let anchor_host =
        hostname_of(anchor).unwrap_or_else(|| anchor.trim().to_ascii_lowercase());
    if anchor_host.is_empty() {
        return false;
    }
    finished_host == anchor_host
        || finished_host.ends_with(&format!(".{anchor_host}"))
        || anchor_host.ends_with(&format!(".{finished_host}"))
}

/// Defense-in-depth guard for tweaks URL tracking (M6-2 fix round):
/// should a Finished URL be recorded as the tracked URL? Accepts when
/// the finished host matches the opened host or the currently tracked
/// anchor, or when both anchors are None (first load, nothing to
/// contradict). Anchors may be a bare hostname or a full URL. The
/// suffix rule runs in both directions (see `host_matches_anchor`):
/// choosing suffix over exact-host also covers apex<->subdomain
/// redirect chains, consistent with `find_rule`. Applies ONLY to the
/// tweaks_url assignment; the load-commit gate is unchanged.
pub fn should_track_tweaks_url(
    finished_url: &str,
    opened_host: Option<&str>,
    current_tracked: Option<&str>,
) -> bool {
    let Some(finished_host) = hostname_of(finished_url) else {
        return false;
    };
    if opened_host.is_none() && current_tracked.is_none() {
        return true;
    }
    if let Some(opened) = opened_host {
        if host_matches_anchor(&finished_host, opened) {
            return true;
        }
    }
    if let Some(tracked) = current_tracked {
        if host_matches_anchor(&finished_host, tracked) {
            return true;
        }
    }
    false
}

/// (desired CSS, diagnostic host label) for the tracked last-Finished
/// URL. The label is the actual hostname ("none" when untracked or
/// unparseable), so logs distinguish subdomains.
pub fn desired_for_url(url: Option<&str>) -> (Option<String>, String) {
    let Some(url) = url else {
        return (None, "none".to_string());
    };
    let host = hostname_of(url).unwrap_or_else(|| "none".to_string());
    match find_rule(url) {
        Some(rule) => (Some(rule.css.clone()), host),
        None => (None, host),
    }
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// The idempotent apply/remove snippet evaled (top frame, same
/// `eval_with_callback` path as the drain snapshot) once per drain
/// cycle. With CSS: ensure `<style id="__sb_tweaks">` in
/// `document.head` (create/append if absent or parented elsewhere),
/// set `textContent` ONLY when it differs (no mutation churn), and
/// return `applied:<host>:<csslen>:tc=<display|none-found>;style=<display>:set|empty`
/// (the probe covers the Aether `.top-content` element plus the style
/// element itself). Without CSS: remove the style if present and
/// return `removed:<host>`, else `absent:<host>`. A null head (early
/// document) returns `no-head`; any throw returns `error:<msg>`.
pub fn apply_js(css: Option<&str>, host: &str) -> String {
    let host_json = js_string(host);
    let style_json = js_string(STYLE_ID);
    match css {
        Some(css) => {
            let css_json = js_string(css);
            format!(
                "(function(){{try{{if(!document.head){{return \"no-head\";}}var css={css_json};var host={host_json};var st=document.getElementById({style_json});if(!st){{st=document.createElement(\"style\");st.id={style_json};document.head.appendChild(st);}}else if(st.parentNode!==document.head){{document.head.appendChild(st);}}if(st.textContent!==css){{st.textContent=css;}}var tc=document.querySelector(\".top-content\");var probe=\"tc=\"+(tc?getComputedStyle(tc).display:\"none-found\")+\";style=\"+getComputedStyle(st).display+\":\"+(st.textContent.length>0?\"set\":\"empty\");return \"applied:\"+host+\":\"+css.length+\":\"+probe;}}catch(e){{return \"error:\"+(e&&e.message?e.message:\"unknown\");}}}})()"
            )
        }
        None => {
            format!(
                "(function(){{try{{var host={host_json};var st=document.getElementById({style_json});if(st){{st.remove();return \"removed:\"+host;}}return \"absent:\"+host;}}catch(e){{return \"error:\"+(e&&e.message?e.message:\"unknown\");}}}})()"
            )
        }
    }
}

/// Snippet for the tracked URL (None = no Finished URL yet, or a
/// host-less/invalid one): apply its rule CSS, or the removal path.
pub fn tweaks_apply_js_for_url(url: Option<&str>) -> String {
    let (css, host) = desired_for_url(url);
    apply_js(css.as_deref(), &host)
}

/// Normalize an `eval_with_callback` result to the snippet's return
/// string: wry hands back the JSON encoding of the JS value, so a
/// quoted string unwraps; anything else is used raw (trimmed).
pub fn parse_tweaks_result(res: &str) -> String {
    match serde_json::from_str::<Value>(res) {
        Ok(Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(_) => res.trim().trim_matches('"').to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_host_match_each_rule() {
        for (url, host) in [
            ("https://on.kinohub.vip/watch/1", "on.kinohub.vip"),
            ("https://aether.ist/movie/1", "aether.ist"),
            ("https://vidnest.fun/embed/x", "vidnest.fun"),
            ("https://frembed.uno/e/x", "frembed.uno"),
        ] {
            let rule = find_rule(url).unwrap_or_else(|| panic!("expected rule for {url}"));
            assert_eq!(rule.hosts, &[host], "matched host pin for {url}");
            assert!(tweaks_css_for_url(url).is_some(), "css for {url}");
        }
    }

    #[test]
    fn subdomain_match() {
        for url in [
            "https://www.aether.ist/movie/1",
            "https://cdn.aether.ist/x",
            "https://sub.on.kinohub.vip/watch/1",
            "https://www.vidnest.fun/e/x",
            "https://api.frembed.uno/e/x",
        ] {
            assert!(find_rule(url).is_some(), "expected rule for {url}");
        }
    }

    #[test]
    fn suffix_attack_no_match() {
        for url in [
            "https://evilaether.ist/movie/1",
            "https://notaether.ist/movie/1",
            "https://aether.ist.evil.com/movie/1",
            "https://fakeon.kinohub.vip/watch/1",
            "https://on.kinohub.vip.evil.com/watch/1",
            "https://evilvidnest.fun/e/x",
            "https://frembed.uno.evil.com/e/x",
            "https://example.com/aether.ist",
        ] {
            assert!(find_rule(url).is_none(), "expected no rule for {url}");
            assert!(tweaks_css_for_url(url).is_none(), "no css for {url}");
        }
    }

    #[test]
    fn invalid_url_no_match() {
        for url in ["", "not a url", "://missing-scheme", "https://"] {
            assert!(find_rule(url).is_none(), "expected no rule for {url:?}");
            assert!(tweaks_css_for_url(url).is_none());
        }
    }

    #[test]
    fn uppercase_scheme_and_host_normalized() {
        assert!(find_rule("HTTPS://AETHER.IST/movie/1").is_some());
        assert!(find_rule("HtTpS://WWW.AETHER.IST/movie/1").is_some());
        assert!(find_rule("https://ON.KINOHUB.VIP/watch/1").is_some());
    }

    #[test]
    fn url_with_port_matches_by_hostname() {
        assert!(find_rule("https://aether.ist:8443/movie/1").is_some());
        assert_eq!(
            tweaks_css_for_url("https://www.aether.ist:8443/movie/1"),
            tweaks_css_for_url("https://aether.ist/movie/1")
        );
    }

    #[test]
    fn about_blank_fallback_none() {
        assert!(find_rule("about:blank").is_none());
        assert_eq!(tweaks_css_for_url("about:blank"), None);
        let js = tweaks_apply_js_for_url(Some("about:blank"));
        assert!(js.contains("removed:"), "removal path for about:blank: {js}");
    }

    #[test]
    fn kinohub_css_pins() {
        let css = tweaks_css_for_url("https://on.kinohub.vip/watch/1").unwrap();
        for pin in [
            "html, body {",
            "overflow: hidden !important;",
            "background: #000 !important;",
            "body * {",
            "visibility: hidden !important;",
            "section.player_section,",
            "section.player_section * {",
            "visibility: visible !important;",
            "position: fixed !important;",
            "inset: 0 !important;",
            "width: 100vw !important;",
            "height: 100vh !important;",
            "max-width: none !important;",
            "margin: 0 !important;",
            "z-index: 2147483647 !important;",
            "overflow: auto !important;",
        ] {
            assert!(css.contains(pin), "kinohub css missing pin {pin:?}: {css}");
        }
        let expected = concat!(
            "\n    html, body {\n",
            "      overflow: hidden !important;\n",
            "      background: #000 !important;\n",
            "    }\n",
            "    /* Hide everything ... */\n",
            "    body * {\n",
            "      visibility: hidden !important;\n",
            "    }\n",
            "    /* ... except the target element and its content */\n",
            "    section.player_section,\n",
            "    section.player_section * {\n",
            "      visibility: visible !important;\n",
            "    }\n",
            "    /* Let the target fill the whole view */\n",
            "    section.player_section {\n",
            "      position: fixed !important;\n",
            "      inset: 0 !important;\n",
            "      width: 100vw !important;\n",
            "      height: 100vh !important;\n",
            "      max-width: none !important;\n",
            "      margin: 0 !important;\n",
            "      z-index: 2147483647 !important;\n",
            "      background: #000 !important;\n",
            "      overflow: auto !important;\n",
            "    }\n",
            "  ",
        );
        assert_eq!(css, expected);
        assert_eq!(only_element_css("section.player_section"), expected);
    }

    #[test]
    fn aether_css_all_six_selectors_verbatim() {
        let css = tweaks_css_for_url("https://aether.ist/movie/1").unwrap();
        for selector in [
            "div:has(> .top-content)",
            ".top-content",
            "[id=\"__overlayRouter::episodes\"]",
            "[id=\"__overlayRouter::episodes\"] + button",
            "a.tabbable[class*=\"cancelHover\"]",
            "button.tabbable.p-2.rounded-full:has(> span.text-xl > svg[width=\"18\"][height=\"18\"])",
        ] {
            assert!(css.contains(selector), "aether css missing {selector:?}: {css}");
        }
        assert!(css.starts_with("div:has(> .top-content)"), "first selector: {css}");
        assert!(
            css.ends_with(" { display: none !important; }"),
            "hideCss declaration block: {css}"
        );
        let expected = hide_css(&[
            "div:has(> .top-content)",
            ".top-content",
            "[id=\"__overlayRouter::episodes\"]",
            "[id=\"__overlayRouter::episodes\"] + button",
            "a.tabbable[class*=\"cancelHover\"]",
            "button.tabbable.p-2.rounded-full:has(> span.text-xl > svg[width=\"18\"][height=\"18\"])",
        ]);
        assert_eq!(css, expected);
    }

    #[test]
    fn vidnest_and_frembed_css_exact() {
        assert_eq!(
            tweaks_css_for_url("https://vidnest.fun/e/x").unwrap(),
            ".popup-selector,\n#overlay-id { display: none !important; }"
        );
        assert_eq!(
            tweaks_css_for_url("https://frembed.uno/e/x").unwrap(),
            ".popup-selector { display: none !important; }"
        );
        assert_eq!(
            hide_css(&[".popup-selector", "#overlay-id"]),
            ".popup-selector,\n#overlay-id { display: none !important; }"
        );
        assert_eq!(
            hide_css(&[".popup-selector"]),
            ".popup-selector { display: none !important; }"
        );
    }

    #[test]
    fn apply_snippet_shape_pins() {
        let js = tweaks_apply_js_for_url(Some("https://www.aether.ist/movie/1"));
        for pin in [
            "__sb_tweaks",
            "document.head",
            "createElement",
            "appendChild",
            "textContent",
            "getElementById",
            ".top-content",
            "none-found",
            "getComputedStyle",
            "applied:",
            "no-head",
            "div:has(> .top-content)",
        ] {
            assert!(js.contains(pin), "apply snippet missing {pin:?}: {js}");
        }
        assert!(js.contains("st.textContent!==css"), "guard pin: {js}");
        assert!(js.contains("www.aether.ist"), "host label pin: {js}");
    }

    #[test]
    fn removal_snippet_shape_pins() {
        for js in [
            tweaks_apply_js_for_url(Some("https://example.com/x")),
            tweaks_apply_js_for_url(None),
        ] {
            assert!(js.contains("__sb_tweaks"), "removal id pin: {js}");
            assert!(js.contains(".remove()"), "removal path pin: {js}");
            assert!(js.contains("removed:"), "removed diagnostic pin: {js}");
            assert!(js.contains("absent:"), "absent diagnostic pin: {js}");
            assert!(!js.contains("textContent=css"), "no apply in removal: {js}");
        }
    }

    #[test]
    fn should_track_tweaks_url_guard_matrix() {
        // First load: no anchors yet, anything (parseable) accepted.
        assert!(should_track_tweaks_url("https://anything.example/x", None, None));
        // Same host as opened.
        assert!(should_track_tweaks_url("https://aether.ist/m", Some("aether.ist"), None));
        // Subdomain of opened host (suffix rule, as in find_rule).
        assert!(should_track_tweaks_url("https://sub.aether.ist/m", Some("aether.ist"), None));
        // Apex redirect from a www opened host (reciprocal suffix).
        assert!(should_track_tweaks_url("https://aether.ist/m", Some("www.aether.ist"), None));
        // Tracked-host redirect chain: finished relates to the tracked
        // anchor but not to the opened host.
        assert!(should_track_tweaks_url(
            "https://sub.www.aether.ist/m",
            Some("example.com"),
            Some("https://www.aether.ist/m"),
        ));
        // Cross-host noise rejected.
        assert!(!should_track_tweaks_url(
            "https://ads.example.com/x",
            Some("aether.ist"),
            Some("https://aether.ist/m"),
        ));
        // Suffix attacks rejected (dot-boundary checks).
        assert!(!should_track_tweaks_url("https://evilaether.ist/m", Some("aether.ist"), None));
        assert!(!should_track_tweaks_url("https://aether.ist.evil.com/m", Some("aether.ist"), None));
        // Ports are ignored (hostname via URL parser).
        assert!(should_track_tweaks_url("https://aether.ist:8443/m", Some("aether.ist"), None));
        // Invalid finished URL never tracked.
        assert!(!should_track_tweaks_url("not a url", None, None));
    }

    #[test]
    fn parse_result_unwraps_quoted_callback_string() {
        let inner = "applied:aether.ist:300:tc=none-found;style=none:set";
        let quoted = serde_json::to_string(inner).unwrap();
        assert_eq!(parse_tweaks_result(&quoted), inner);
        assert_eq!(parse_tweaks_result(inner), inner);
        assert_eq!(parse_tweaks_result("removed:example.com"), "removed:example.com");
    }

    #[test]
    fn desired_for_url_labels() {
        let (css, host) = desired_for_url(Some("https://www.aether.ist/m/1"));
        assert!(css.is_some());
        assert_eq!(host, "www.aether.ist");
        let (css, host) = desired_for_url(Some("https://example.com/x"));
        assert!(css.is_none());
        assert_eq!(host, "example.com");
        let (css, host) = desired_for_url(None);
        assert!(css.is_none());
        assert_eq!(host, "none");
    }
}
