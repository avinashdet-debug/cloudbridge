//! Bounded Metalink/HTTP discovery from an existing file probe. No search API.
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{dns::{Addrs,Name,Resolve,Resolving}, header::HeaderMap, Client, Url};
use std::{net::IpAddr, sync::Arc, time::Duration};

#[derive(Default, Debug)]
pub struct Hints {
    pub digest: Option<String>,
    pub urls: Vec<String>,
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a,b,c,_] = v.octets();
            !(v.is_private() || v.is_loopback() || v.is_link_local() || v.is_documentation()
                || a == 0 || a >= 224 || a == 100 && (64..=127).contains(&b)
                || a == 198 && (18..=19).contains(&b) || a == 192 && (b == 0 && c == 0 || b == 88 && c == 99))
        }
        IpAddr::V6(v) => {
            let [a,b,..] = v.segments();
            (0x2000..=0x3fff).contains(&a) && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8)) && a != 0x3fff
        }
    }
}

struct PublicDns;
impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0)).await?
                .filter(|a| public_ip(a.ip())).collect::<Vec<_>>();
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub fn client() -> reqwest::Result<Client> {
    Client::builder().dns_resolver(Arc::new(PublicDns))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4)).read_timeout(Duration::from_secs(8))
        .user_agent(concat!("CloudBridge/", env!("CARGO_PKG_VERSION")))
        .tcp_nodelay(true).build()
}

fn local(u: &Url) -> bool {
    matches!(u.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
}

fn eligible(base: &Url, target: &Url) -> bool {
    if !target.username().is_empty() || target.password().is_some() || target.fragment().is_some() {
        return false;
    }
    // Loopback fixtures and local servers can only nominate their own origin.
    if local(base) { return base.origin() == target.origin(); }
    base.scheme() == "https" && target.scheme() == "https" && target.port().is_none()
        && matches!(target.host(), Some(url::Host::Domain(d)) if d.contains('.') && !d.ends_with(".local") && !d.ends_with(".localhost"))
}

// Split only outside URI references and quoted parameter values.
fn split_field(text: &str, sep: char) -> impl Iterator<Item=&str> {
    let (mut uri,mut quote,mut escape) = (false,false,false);
    text.split(move |ch| {
        if escape { escape=false; return false; }
        match ch {
            '\\' if quote => escape=true,
            '"' if !uri => quote=!quote,
            '<' if !quote => uri=true,
            '>' if !quote => uri=false,
            _ => return !quote && !uri && ch == sep,
        }
        false
    })
}

pub fn parse(base: &Url, headers: &HeaderMap) -> Hints {
    let mut hints = Hints::default();
    if base.scheme() != "https" && !local(base) { return hints; }
    for name in ["repr-digest","digest"] {
        for field in headers.get_all(name) {
            let Ok(text) = field.to_str() else { continue };
            for pair in text.split(',') {
                let Some((key,value)) = pair.trim().split_once('=') else { continue };
                if !key.trim().eq_ignore_ascii_case("sha-256") { continue; }
                let raw = value.trim().trim_matches('"');
                let raw = raw.strip_prefix(':').and_then(|s| s.strip_suffix(':')).unwrap_or(raw);
                let Ok(bytes) = STANDARD.decode(raw) else { return Hints::default() };
                if bytes.len() != 32 { return Hints::default(); }
                let sha = hex::encode(bytes);
                if hints.digest.as_ref().is_some_and(|d| d != &sha) { return Hints::default(); }
                hints.digest = Some(sha);
            }
        }
    }
    let mut ranked = Vec::new();
    for field in headers.get_all("link").iter().take(32) {
        let Ok(text) = field.to_str() else { continue };
        for link in split_field(text, ',').take(32) {
            let Some((uri, params)) = link.trim().strip_prefix('<').and_then(|v| v.split_once('>')) else { continue };
            if uri.is_empty() || uri.len() > 2048 { continue; }
            let (mut duplicate,mut priority,mut anchored) = (false,u32::MAX,false);
            for part in split_field(params,';') {
                let Some((key,value)) = part.trim().split_once('=') else { continue };
                let v = value.trim().trim_matches('"');
                match key.trim().to_ascii_lowercase().as_str() {
                    "rel" => duplicate = v.split_ascii_whitespace().any(|s| s.eq_ignore_ascii_case("duplicate")),
                    "pri" => priority = v.parse().unwrap_or(u32::MAX),
                    "anchor" => anchored = true,
                    _ => (),
                }
            }
            if !duplicate || anchored { continue; }
            if let Ok(target) = base.join(uri) {
                if &target != base && eligible(base,&target) { ranked.push((priority,target)); }
            }
        }
    }
    ranked.sort_by_key(|x| x.0);
    for (_,url) in ranked {
        if !hints.urls.iter().any(|s| s == url.as_str()) { hints.urls.push(url.into()); }
        if hints.urls.len() == 8 { break; }
    }
    hints
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranked_http_metalink() {
        let base = Url::parse("https://files.example.org/a").unwrap();
        let mut h = HeaderMap::new();
        h.append("link", r#"<https://b.example.org/a,b>; rel="duplicate"; pri=2; title="x,y", </fast>; rel=duplicate; pri=1"#.parse().unwrap());
        h.append("link", "</fast>; rel=duplicate, </other>; rel=describedby".parse().unwrap());
        h.insert("repr-digest",format!("sha-256=:{}:",STANDARD.encode([7;32])).parse().unwrap());
        let m = parse(&base,&h);
        assert_eq!(m.digest,Some("07".repeat(32)));
        assert_eq!(m.urls, ["https://files.example.org/fast","https://b.example.org/a,b"]);
        h.insert("digest",format!("SHA-256={}",STANDARD.encode([8;32])).parse().unwrap());
        assert!(parse(&base,&h).urls.is_empty());
    }
    #[test]
    fn selection_bounds() {
        let u = Url::parse("https://files.example.org/a").unwrap();
        for s in ["http://other.example.org/a","https://127.0.0.1/a","https://name@a.example.org/a","https://a.example.org:8080/a"] {
            assert!(!eligible(&u,&Url::parse(s).unwrap()));
        }
        for s in ["127.0.0.1","::1","192.168.1.1","169.254.1.1","fc00::1","::ffff:127.0.0.1"] {
            assert!(!public_ip(s.parse().unwrap()));
        }
        assert!(public_ip("1.1.1.1".parse().unwrap()));
    }
}
