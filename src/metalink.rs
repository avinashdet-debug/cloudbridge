//! Lightweight, dependency-free Metalink v3 (.metalink) & v4 (.meta4) parser.
//! Extracts file name, expected SHA-256 digest, total size, and ranked mirror URLs
//! so CloudBridge can race all mirrors and verify integrity automatically.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetalinkEntry {
    pub file_name: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub urls: Vec<String>,
}

fn find_open_tag(haystack: &str, tag: &str) -> Option<usize> {
    let needle = format!("<{}", tag);
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(&needle) {
        let abs = offset + pos;
        let after = abs + needle.len();
        let next = haystack[after..].chars().next();
        if matches!(next, Some('>' | '/' | ' ' | '\t' | '\r' | '\n')) {
            return Some(abs);
        }
        offset = after;
    }
    None
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Extracts all `<file>` entries from a Metalink v3 or v4 XML document.
pub fn parse_metalink(xml: &str) -> Vec<MetalinkEntry> {
    let mut entries = Vec::new();
    let mut rest = xml;

    while let Some(start_idx) = find_open_tag(rest, "file") {
        let after_open = &rest[start_idx..];
        let Some(tag_end) = after_open.find('>') else {
            break;
        };
        let open_tag = &after_open[..tag_end + 1];
        let body_start = &after_open[tag_end + 1..];
        let Some(close_idx) = body_start.find("</file>") else {
            break;
        };
        let body = &body_start[..close_idx];
        rest = &body_start[close_idx + "</file>".len()..];

        let file_name = extract_attr(open_tag, "name")
            .map(|s| crate::manifest::sanitize_filename(&unescape_xml(&s)))
            .unwrap_or_else(|| "download.bin".to_string());

        let size = extract_tag_text(body, "size")
            .and_then(|s| s.trim().parse::<u64>().ok());

        let sha256 = extract_sha256(body);
        let urls = extract_urls(body);
        if !urls.is_empty() {
            entries.push(MetalinkEntry {
                file_name,
                size,
                sha256,
                urls,
            });
        }
    }

    entries
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let key = format!("{}=\"", attr);
    if let Some(pos) = tag.find(&key) {
        let val = &tag[pos + key.len()..];
        if let Some(end) = val.find('"') {
            return Some(val[..end].to_string());
        }
    }
    let key_sq = format!("{}='", attr);
    if let Some(pos) = tag.find(&key_sq) {
        let val = &tag[pos + key_sq.len()..];
        if let Some(end) = val.find('\'') {
            return Some(val[..end].to_string());
        }
    }
    None
}

fn extract_tag_text(body: &str, tag: &str) -> Option<String> {
    let close = format!("</{}>", tag);
    let start = find_open_tag(body, tag)?;
    let after = &body[start..];
    let gt = after.find('>')?;
    let content = &after[gt + 1..];
    let end = content.find(&close)?;
    Some(content[..end].trim().to_string())
}

fn extract_sha256(body: &str) -> Option<String> {
    let mut rest = body;
    while let Some(pos) = find_open_tag(rest, "hash") {
        let after = &rest[pos..];
        let Some(gt) = after.find('>') else { break };
        let open_tag = &after[..gt + 1];
        let content = &after[gt + 1..];
        let Some(end) = content.find("</hash>") else {
            break;
        };
        let digest = content[..end].trim().to_ascii_lowercase();
        let ty = extract_attr(open_tag, "type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if (ty == "sha-256" || ty == "sha256")
            && crate::manifest::is_valid_sha256(&digest)
        {
            return Some(digest);
        }
        rest = &content[end + "</hash>".len()..];
    }
    None
}

fn extract_urls(body: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = body;
    while let Some(pos) = find_open_tag(rest, "url") {
        let after = &rest[pos..];
        let Some(gt) = after.find('>') else { break };
        let content = &after[gt + 1..];
        let Some(end) = content.find("</url>") else {
            break;
        };
        let candidate = unescape_xml(content[..end].trim());
        if (candidate.starts_with("http://") || candidate.starts_with("https://"))
            && !urls.iter().any(|u| u == &candidate)
        {
            urls.push(candidate);
        }
        rest = &content[end + "</url>".len()..];
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_boundaries_entities_mirrors_and_reserved_names() {
        let sha = "0123456789abcdef".repeat(4);
        let xml = format!(
            r#"<metalink><files><file name="CON.txt">
                <size_bytes>999999</size_bytes>
                <size>42</size>
                <hash type="sha-256">{sha}</hash>
                <urlfoo>https://wrong.example.com/nope</urlfoo>
                <url>https://m1.example.com/f?a=1&amp;b=2</url>
                <url>https://m2.example.com/f</url>
                <url>https://m1.example.com/f?a=1&amp;b=2</url>
            </file></files></metalink>"#
        );
        let entries = parse_metalink(&xml);
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.file_name, "_CON.txt");
        assert_eq!(e.size, Some(42));
        assert_eq!(e.sha256.as_deref(), Some(sha.as_str()));
        assert_eq!(
            e.urls,
            vec![
                "https://m1.example.com/f?a=1&b=2".to_string(),
                "https://m2.example.com/f".to_string(),
            ]
        );
    }
}
