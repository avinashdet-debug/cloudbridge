//! Pure-Rust webpage link grabber / site spider for batch-queuing files from any HTML page.

use crate::downloader::classify_category;
use crate::manifest::{percent_decode, sanitize_filename};
use serde::Serialize;
use std::collections::HashSet;
use url::Url;

#[derive(Debug, Clone, Serialize)]
pub struct GrabbedLink {
    pub url: String,
    pub name: String,
    pub category: String,
}

fn unescape_html_attr(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn extract_attr_values(html: &str, attr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let key_dq = format!("{}=\"", attr);
    let key_sq = format!("{}='", attr);

    for (key, quote) in [(&key_dq, '"'), (&key_sq, '\'')] {
        let mut offset = 0usize;
        while let Some(rel) = lower[offset..].find(key.as_str()) {
            let abs = offset + rel;
            // Ensure word boundary before attribute name (avoid matching `data-href=` mistakenly or ok? Better: whitespace).
            let prev = if abs == 0 {
                ' '
            } else {
                html[..abs].chars().next_back().unwrap_or(' ')
            };
            if prev.is_whitespace() || prev == '<' {
                let val_start = abs + key.len();
                if let Some(end_rel) = html[val_start..].find(quote) {
                    let raw = &html[val_start..val_start + end_rel];
                    out.push(unescape_html_attr(raw.trim()));
                    offset = val_start + end_rel + 1;
                    continue;
                }
            }
            offset = abs + key.len();
        }
    }
    out
}

pub fn extract_page_links(base_url: &str, html: &str, filter_ext: Option<&str>) -> Vec<GrabbedLink> {
    let Ok(base) = Url::parse(base_url) else {
        return Vec::new();
    };
    let exts: Vec<String> = filter_ext
        .unwrap_or("")
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut seen = HashSet::new();
    let mut items = Vec::new();

    for attr in ["href", "src"] {
        for raw in extract_attr_values(html, attr) {
            if raw.is_empty()
                || raw.starts_with('#')
                || raw.starts_with("javascript:")
                || raw.starts_with("mailto:")
                || raw.starts_with("data:")
            {
                continue;
            }
            let Ok(joined) = base.join(&raw) else {
                continue;
            };
            let scheme = joined.scheme();
            if scheme != "http" && scheme != "https" && scheme != "ftp" {
                continue;
            }
            let mut clean = joined;
            clean.set_fragment(None);
            let url_str = clean.to_string();

            let last_seg = clean.path().rsplit('/').next().unwrap_or("");
            let decoded_name = percent_decode(last_seg);
            let ext = decoded_name
                .rsplit('.')
                .next()
                .filter(|_| decoded_name.contains('.'))
                .unwrap_or("")
                .to_ascii_lowercase();

            if !exts.is_empty() && !exts.iter().any(|e| e == &ext) {
                continue;
            }
            if exts.is_empty() && ext.is_empty() {
                continue;
            }
            // Skip common non-download web chrome assets when no explicit filter is given.
            if exts.is_empty()
                && matches!(
                    ext.as_str(),
                    "html" | "htm" | "php" | "asp" | "aspx" | "css" | "js" | "mjs" | "ico" | "svg"
                )
            {
                continue;
            }
            if (url_str.ends_with(".m3u8") || url_str.ends_with(".mpd"))
                && crate::hls::is_restricted_host(&url_str)
            {
                continue;
            }
            if !seen.insert(url_str.clone()) {
                continue;
            }
            let name = sanitize_filename(&decoded_name);
            let category = classify_category(&name, None);
            items.push(GrabbedLink {
                url: url_str,
                name,
                category,
            });
            if items.len() >= 200 {
                return items;
            }
        }
    }
    items
}

pub fn extract_same_origin_subpages(base_url: &str, html: &str, limit: usize) -> Vec<String> {
    let Ok(base) = Url::parse(base_url) else {
        return Vec::new();
    };
    let Some(base_host) = base.host_str().map(|s| s.to_ascii_lowercase()) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    seen.insert(base_url.split('#').next().unwrap_or(base_url).to_string());
    let mut out = Vec::new();
    for raw in extract_attr_values(html, "href") {
        if raw.is_empty()
            || raw.starts_with('#')
            || raw.starts_with("javascript:")
            || raw.starts_with("mailto:")
            || raw.starts_with("data:")
        {
            continue;
        }
        let Ok(mut joined) = base.join(&raw) else {
            continue;
        };
        if joined.scheme() != "http" && joined.scheme() != "https" {
            continue;
        }
        if joined
            .host_str()
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
            != Some(base_host.as_str())
        {
            continue;
        }
        joined.set_fragment(None);
        let url_str = joined.to_string();
        let lower = url_str.to_ascii_lowercase();
        if lower.contains("logout")
            || lower.contains("signout")
            || lower.contains("delete")
            || lower.contains("login")
            || lower.contains("?") && !lower.contains("page=") && !lower.contains("dir=")
        {
            continue;
        }
        let path = joined.path();
        let last = path.rsplit('/').next().unwrap_or("");
        let ext = last
            .rsplit('.')
            .next()
            .filter(|_| last.contains('.'))
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_page = path.ends_with('/') || ext.is_empty() || matches!(ext.as_str(), "html" | "htm");
        if !is_page {
            continue;
        }
        if !seen.insert(url_str.clone()) {
            continue;
        }
        out.push(url_str);
        if out.len() >= limit {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_same_origin_subpages_safely() {
        let html = r#"
          <a href="/releases/v1/">v1</a>
          <a href="docs/page2.html">p2</a>
          <a href="https://evil.example.com/other/">off-origin</a>
          <a href="/logout">logout</a>
          <a href="/file.zip">zip</a>
        "#;
        let sub = extract_same_origin_subpages("https://example.com/releases/", html, 8);
        assert_eq!(sub.len(), 2);
        assert!(sub.contains(&"https://example.com/releases/v1/".to_string()));
        assert!(sub.contains(&"https://example.com/releases/docs/page2.html".to_string()));
    }

    #[test]
    fn extracts_relative_entities_filters_and_dedupes() {
        let html = r#"
          <html>
            <a href="files/archive%201.zip?dl=1&amp;v=2">zip</a>
            <a href="files/archive%201.zip?dl=1&amp;v=2">dup</a>
            <a href="/docs/guide.pdf">pdf</a>
            <a href="about.html">ignore html</a>
            <a href="mailto:hi@example.com">ignore mail</a>
            <video src="media/clip.mp4"></video>
            <script src="app.js"></script>
          </html>
        "#;
        let all = extract_page_links("https://example.com/dir/index.html", html, None);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].url, "https://example.com/dir/files/archive%201.zip?dl=1&v=2");
        assert_eq!(all[0].name, "archive 1.zip");
        assert_eq!(all[0].category, "archive");
        assert_eq!(all[1].url, "https://example.com/docs/guide.pdf");
        assert_eq!(all[2].url, "https://example.com/dir/media/clip.mp4");

        let only_pdf = extract_page_links("https://example.com/dir/index.html", html, Some("pdf"));
        assert_eq!(only_pdf.len(), 1);
        assert_eq!(only_pdf[0].name, "guide.pdf");
    }
}
