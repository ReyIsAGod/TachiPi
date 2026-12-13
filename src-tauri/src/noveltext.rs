//! Novel chapter HTML sanitisation (lightnovel.md P4). Plugin HTML is
//! untrusted: allowlist tags/attrs, drop scripts/handlers/javascript: URLs,
//! absolutise img/link URLs, then rewrite images through the loopback route.
use crate::source::percent_encode;

const ALLOWED: &[&str] = &[
    "p", "br", "h1", "h2", "h3", "h4", "h5", "h6", "blockquote", "em", "strong", "i", "b", "u", "s", "ul", "ol", "li", "a", "img", "code", "pre", "hr", "div", "span", "table", "thead", "tbody", "tr", "td", "th",
];
const DROP: &[&str] = &["script", "style", "iframe", "object", "embed", "form", "input", "button", "svg", "math", "link", "meta", "title", "head", "noscript", "template"];
const DROP_CONTENT: &[&str] = &["script", "style", "noscript", "template", "iframe", "object", "form", "button", "svg", "math", "title"];

fn esc_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
fn esc_attr(s: &str) -> String {
    esc_text(s).replace('"', "&quot;")
}

fn resolve(base: &str, url: &str) -> Option<String> {
    let u = url.trim();
    if u.is_empty() {
        return None;
    }
    let lower = u.to_lowercase();
    if lower.starts_with("javascript:") || lower.starts_with("data:") || lower.starts_with("vbscript:") {
        return None;
    }
    if u.starts_with("http://") || u.starts_with("https://") {
        return Some(u.to_string());
    }
    if u.starts_with("//") {
        return Some(format!("https:{u}"));
    }
    if base.is_empty() {
        return None;
    }
    if u.starts_with('/') {
        if let Some((scheme, rest)) = base.split_once("://") {
            let host = rest.split('/').next().unwrap_or("");
            return Some(format!("{scheme}://{host}{u}"));
        }
        return None;
    }
    let b = if base.ends_with('/') { base.to_string() } else { format!("{base}/") };
    Some(format!("{b}{u}"))
}

/// Sanitise plugin chapter HTML. `image_base` is the app loopback base
/// (may be empty during tests — then absolute http(s) srcs are kept).
pub fn sanitize(html: &str, site_base: &str, image_base: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let lower_html = html.to_lowercase();
    let mut i = 0usize;
    while i < html.len() {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                match html[i..].find("-->") {
                    Some(end) => {
                        i += end + 3;
                        continue;
                    }
                    None => break,
                }
            }
            let mut j = i + 1;
            let mut quote: Option<u8> = None;
            while j < html.len() {
                let c = bytes[j];
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if c == b'"' || c == b'\'' => quote = Some(c),
                    None if c == b'>' => break,
                    None => {}
                }
                j += 1;
            }
            if j >= html.len() {
                break;
            }
            let tag_inner = &html[i + 1..j];
            i = j + 1;
            let (closing, name, attrs) = parse_tag(tag_inner);
            if name.is_empty() {
                continue;
            }
            if closing {
                if ALLOWED.contains(&name.as_str()) && name != "br" && name != "hr" && name != "img" {
                    out.push_str(&format!("</{name}>"));
                }
                continue;
            }
            if DROP.contains(&name.as_str()) {
                if DROP_CONTENT.contains(&name.as_str()) {
                    let close_pat = format!("</{name}");
                    if let Some(pos) = lower_html[i..].find(&close_pat) {
                        i += pos;
                        if let Some(gt) = html[i..].find('>') {
                            i += gt + 1;
                        }
                    }
                }
                continue;
            }
            if !ALLOWED.contains(&name.as_str()) {
                continue; // unwrap unknown tags, keep children text
            }
            match name.as_str() {
                "br" | "hr" => out.push_str(&format!("<{name}>")),
                "img" => {
                    if let Some(src) = attr(&attrs, "src").and_then(|u| resolve(site_base, &u)) {
                        let target = if image_base.is_empty() {
                            src.clone()
                        } else {
                            format!("{}/img/{}", image_base.trim_end_matches('/'), percent_encode(&src))
                        };
                        out.push_str(&format!("<img src=\"{}\" loading=\"lazy\"", esc_attr(&target)));
                        if let Some(alt) = attr(&attrs, "alt") {
                            if !alt.is_empty() {
                                out.push_str(&format!(" alt=\"{}\"", esc_attr(&alt)));
                            }
                        }
                        out.push('>');
                    }
                }
                "a" => match attr(&attrs, "href").and_then(|u| resolve(site_base, &u)) {
                    Some(h) => out.push_str(&format!("<a href=\"{}\" target=\"_blank\" rel=\"noreferrer noopener\">", esc_attr(&h))),
                    None => out.push_str("<a>"),
                },
                _ => out.push_str(&format!("<{name}>")),
            }
        } else {
            let next = html[i..].find('<').map(|p| i + p).unwrap_or(html.len());
            out.push_str(&esc_text(&decode_entities(&html[i..next])));
            i = next;
        }
    }
    out
}

fn parse_tag(inner: &str) -> (bool, String, String) {
    let s = inner.trim();
    let (closing, rest) = if let Some(r) = s.strip_prefix('/') { (true, r.trim_start()) } else { (false, s) };
    let name_end = rest.find(|c: char| c.is_whitespace() || c == '/' || c == '>').unwrap_or(rest.len());
    let name = rest[..name_end].to_lowercase();
    let attrs = rest[name_end..].trim_end_matches('/').trim().to_string();
    (closing, name, attrs)
}

fn attr(attrs: &str, want: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let lower = attrs.to_lowercase();
    let mut i = 0usize;
    while i < lower.len() {
        while i < lower.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= lower.len() {
            break;
        }
        let start = i;
        while i < lower.len() && bytes[i] != b'=' && !(bytes[i] as char).is_whitespace() {
            i += 1;
        }
        let name = &lower[start..i];
        while i < lower.len() && (bytes[i] as char).is_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < lower.len() && bytes[i] == b'=' {
            i += 1;
            while i < lower.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i < lower.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vstart = i;
                while i < lower.len() && bytes[i] != q {
                    i += 1;
                }
                value = attrs[vstart..i].to_string();
                if i < lower.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < lower.len() && !(bytes[i] as char).is_whitespace() {
                    i += 1;
                }
                value = attrs[vstart..i].to_string();
            }
        }
        if name == want {
            return Some(decode_entities(&value));
        }
    }
    None
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some(end) = tail.find(';') {
            let ent = &tail[1..end];
            let decoded: Option<String> = match ent {
                "amp" => Some("&".into()),
                "lt" => Some("<".into()),
                "gt" => Some(">".into()),
                "quot" => Some("\"".into()),
                "apos" => Some("'".into()),
                "nbsp" => Some("\u{00a0}".into()),
                _ => {
                    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32).map(|c| c.to_string())
                    } else if let Some(dec) = ent.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string())
                    } else {
                        None
                    }
                }
            };
            if let Some(d) = decoded {
                out.push_str(&d);
                rest = &tail[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_scripts_and_handlers() {
        let html = r#"<p onclick="x()">Hi <script>alert(1)</script><em>there</em></p><iframe src="https://x"></iframe>"#;
        let out = sanitize(html, "https://site.example", "");
        assert!(!out.contains("script"));
        assert!(!out.contains("onclick"));
        assert!(!out.contains("iframe"));
        assert!(out.contains("<p>Hi"));
        assert!(out.contains("<em>there</em>"));
    }

    #[test]
    fn resolves_and_rewrites_images() {
        let html = r#"<p><img src="/a.jpg" onerror="x()"><img src="data:image/png;base64,xx"><a href="javascript:evil()">link</a></p>"#;
        let out = sanitize(html, "https://site.example/novel", "http://127.0.0.1:9");
        assert!(out.contains("http://127.0.0.1:9/img/https%3A%2F%2Fsite.example%2Fa.jpg"), "{out}");
        assert!(!out.contains("data:image"));
        assert!(!out.contains("javascript:"));
        assert!(out.contains("<a>link</a>"));
    }

    #[test]
    fn decodes_entities_once() {
        let out = sanitize("<p>Tom &amp; Jerry &lt;3</p>", "", "");
        assert_eq!(out, "<p>Tom &amp; Jerry &lt;3</p>");
    }
}
