//! The committed GUI build must run under `SECURITY_HEADERS`' strict CSP,
//! which allows no inline script or style. This guards the build itself: a
//! future UI change that adds an inline `<script>`, a `style` attribute, or
//! parsed markup would be blocked by the browser, and nothing else in the
//! test suite loads the page in one.

#![allow(clippy::unwrap_used, clippy::expect_used)]

const DIST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/dist");

#[test]
fn index_html_has_no_inline_script_or_style() {
    let html = std::fs::read_to_string(format!("{DIST}/index.html")).unwrap();
    for tag in html.split("<script").skip(1) {
        let open = &tag[..tag.find('>').unwrap()];
        assert!(
            open.contains("src="),
            "inline <script> in index.html: <script{open}>"
        );
    }
    assert!(
        !html.contains("<style"),
        "a <style> element needs 'unsafe-inline'"
    );
    assert!(
        !html.contains(" style="),
        "a style attribute needs 'unsafe-inline'"
    );
}

#[test]
fn bundled_scripts_only_clear_inner_html() {
    for entry in std::fs::read_dir(format!("{DIST}/assets")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("js") {
            continue;
        }
        let js = std::fs::read_to_string(&path).unwrap();
        for (i, _) in js.match_indices("innerHTML=") {
            assert!(
                js[i + "innerHTML=".len()..].starts_with("\"\""),
                "{} assigns innerHTML something other than \"\": markup it parses may carry style attributes",
                path.display()
            );
        }
        for banned in [
            "insertAdjacentHTML",
            "outerHTML=",
            "setAttribute(\"style\"",
            "document.write",
        ] {
            assert!(!js.contains(banned), "{} uses {banned}", path.display());
        }
    }
}
