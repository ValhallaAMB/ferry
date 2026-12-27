//! Free downloads from 1fichier, without an account or a debrid service.
//!
//! The link is a page: it counts a minute down (or half an hour and more,
//! after a few downloads), and then its form gives the file's address. Ferry does the same, waiting what the page says. As a
//! guest that address works for one request only, and one file at a time:
//! never ask for it before the download itself, and use one connection.
//! The queue is in aria2.rs (`free_turn`); here, only the pages.

use crate::net::{self, Opts};

/// What rows call it, and `Rec::via` for its downloads.
pub const NAME: &str = "1fichier";

/// 1fichier's domains (its help page): the same links on all of them.
const DOMAINS: [&str; 11] = [
    "1fichier.com", "alterupload.com", "cjoint.net", "desfichiers.com", "dfichiers.com", "dl4free.com", "megadl.fr", "mesfichiers.org",
    "piecejointe.net", "pjointe.com", "tenvoi.com",
];

/// What a page says.
#[derive(Debug, PartialEq, Clone)]
pub enum Page {
    /// The form can be sent after these seconds.
    Wait(u64),
    /// Not now (another download running, too many people): ask again later.
    Busy(u64),
    /// The file's address.
    Link(String),
    /// The browser's own session gets the file from the link itself.
    Direct,
    /// It can't be downloaded: why, as a text to translate or debrid's
    /// password errors.
    No(&'static str),
}

/// No page is asked to wait longer than this.
const DAY: u64 = 24 * 3600;

const GONE: &str = crate::i18n::mark("1fichier no longer has this file");
const SUBSCRIBERS: &str = crate::i18n::mark("1fichier only gives this file to its subscribers");
const CAPTCHA: &str = crate::i18n::mark("1fichier asks for a captcha: download it from the browser");
const UNKNOWN: &str = crate::i18n::mark("Ferry doesn't understand 1fichier's answer: download it from the browser");

/// The file's id in a link of 1fichier ("https://1fichier.com/?abc123&af=1").
fn id_of(url: &str) -> Option<&str> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let (host, query) = rest.split_once("/?")?;
    let host = host.to_ascii_lowercase();
    if !DOMAINS.contains(&host.trim_start_matches("www.")) {
        return None;
    }
    let id = query.split(['&', '#']).next()?;
    ((5..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

/// What to call a link until its page says the file's name.
pub fn link_name(url: &str) -> Option<String> {
    id_of(url).map(|id| format!("{NAME} · {id}"))
}

/// Is this a link to a file on 1fichier?
pub fn handles(url: &str) -> bool {
    id_of(url).is_some()
}

fn page_url(url: &str) -> Option<String> {
    // FERRY_1FICHIER_TEST=http://127.0.0.1:PORT is a local stand-in.
    let base = std::env::var("FERRY_1FICHIER_TEST").unwrap_or_else(|_| "https://1fichier.com".into());
    id_of(url).map(|id| format!("{}/?{id}", base.trim_end_matches('/')))
}

/// Opens the page (`send` = sends its form, once the wait is over). Gives
/// what it says and the file's name. Blocking: call it off the UI thread.
pub fn ask(url: &str, send: bool, password: Option<&str>) -> Result<(Page, String), String> {
    let page = page_url(url).ok_or("bad url")?;
    let clean = |s: &str| !s.is_empty() && !s.contains(['\r', '\n']);
    let extra = crate::aria2::browser_extra(url).filter(|x| clean(&x.cookie));
    if let Some(x) = extra.as_ref().filter(|_| !send) {
        // Sent by the extension, maybe signed in: a subscriber gets the file
        // right away, as the browser would.
        let r = net::probe(&page, &x.cookie, &x.referer, &x.user_agent)?;
        let html = r.headers.lines().any(|l| l.to_ascii_lowercase().starts_with("content-type:") && l.to_ascii_lowercase().contains("html"));
        if (200..300).contains(&r.status) && !html {
            return Ok((Page::Direct, String::new()));
        }
    }
    // In English, whatever the language of the PC: some answers are only text.
    let mut cookies: Vec<&str> = extra.iter().flat_map(|x| x.cookie.split(';')).map(str::trim).filter(|c| !c.is_empty() && !c.starts_with("LG=")).collect();
    cookies.push("LG=en");
    let headers = format!("Cookie: {}\r\nReferer: {page}\r\n", cookies.join("; "));
    let agent = extra.as_ref().map(|x| x.user_agent.as_str()).filter(|a| clean(a));
    let o = Opts { accept: "text/html", max: 2 << 20, headers, agent, ..Default::default() };
    let form = net::form(&password.map(|p| vec![("pass", p)]).unwrap_or_default());
    let r = net::send_with(if send { "POST" } else { "GET" }, &page, send.then_some(form.as_str()), &o)?;
    if r.status >= 500 {
        return Err(format!("HTTP {}", r.status));
    }
    let html = String::from_utf8_lossy(&r.body);
    let mut p = read(r.status, &html);
    if p == Page::No(crate::debrid::NEEDS_PASSWORD) && password.is_some() {
        p = Page::No(crate::debrid::BAD_PASSWORD);
    }
    // The password goes with the form: with one given, wait as for any other.
    if let (false, Some(_), Some(s)) = (send, password, countdown(&html)) {
        p = Page::Wait(s);
    }
    Ok((p, name_in(&html)))
}

/// "var ct = 60;" or "var ct = 33*60;": the seconds the page counts down.
fn countdown(html: &str) -> Option<u64> {
    let at = html.find("var ct")? + "var ct".len();
    let sum = html[at..].trim_start().strip_prefix('=')?.split(';').next()?;
    sum.split('*').try_fold(1u64, |n, x| x.trim().parse::<u64>().ok().and_then(|x| n.checked_mul(x)))
}

/// The number a text starts with.
fn number(s: &str) -> Option<u64> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s[..end].parse().ok()
}

/// What a page says.
fn read(status: u32, html: &str) -> Page {
    if let Some(l) = link_in(html) {
        return Page::Link(l);
    }
    let l = html.to_lowercase();
    if status == 404 || status == 410 || l.contains("file has been deleted") || l.contains("file not found") {
        return Page::No(GONE);
    }
    if l.contains("name=\"pass\"") {
        return Page::No(crate::debrid::NEEDS_PASSWORD);
    }
    if let Some(s) = countdown(html) {
        return Page::Wait(s.min(DAY));
    }
    if let Some(m) = l.split("must wait").skip(1).find_map(|x| number(x.trim_start())) {
        return Page::Busy(m.saturating_mul(60).clamp(60, DAY));
    }
    if ["only download one file at", "limited due to high demand", "in maintenance"].iter().any(|t| l.contains(t)) || status == 429 {
        return Page::Busy(300);
    }
    if l.contains("need a subscription") || l.contains("not possible to unregistered users") {
        return Page::No(SUBSCRIBERS);
    }
    if ["cf-turnstile", "g-recaptcha", "h-captcha", "hcaptcha.com", "challenges.cloudflare.com"].iter().any(|t| l.contains(t)) {
        return Page::No(CAPTCHA);
    }
    Page::No(UNKNOWN)
}

/// The file's address: a link to one of its servers (a-7.1fichier.com/c123).
fn link_in(html: &str) -> Option<String> {
    let test = std::env::var("FERRY_1FICHIER_TEST").ok();
    html.split("<a ").skip(1).find_map(|a| {
        let tag = a.split('>').next()?;
        let url = tag.split_once("href=\"")?.1.split('"').next()?;
        let (host, path) = url.strip_prefix("https://").and_then(|r| r.split_once('/')).unwrap_or(("", ""));
        // Not the site's own pages, on 1fichier.com and img.1fichier.com.
        let server = host.strip_suffix(".1fichier.com").is_some_and(|s| !matches!(s, "" | "www" | "img" | "api"));
        let file = path.len() > 5 && path.bytes().all(|b| b.is_ascii_alphanumeric());
        let ours = test.as_ref().is_some_and(|t| url.starts_with(&format!("{t}/c")));
        ((server && file) || ours).then(|| url.to_string())
    })
}

/// The file's name in its page.
fn name_in(html: &str) -> String {
    let Some((_, rest)) = html.split_once("class=\"tier-name\">") else { return String::new() };
    let name = rest.split('<').next().unwrap_or("").trim();
    let name = name.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    // Only a name: nothing that could choose the folder.
    name.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        for u in ["https://1fichier.com/?swtms2ev53be2jhrlmnl", "http://www.1fichier.com/?abcde12345", "https://1fichier.com/?abcde12345&af=62851", "https://dl4free.com/?abcde12345"] {
            assert!(handles(u), "{u}");
        }
        for u in [
            "https://1fichier.com/", "https://1fichier.com/dir/XyZ", "https://1fichier.com/tarifs.html", "https://1fichier.com/?a", "https://a-7.1fichier.com/c1294157514",
            "https://example.com/?abcde12345", "https://1fichier.com.example.com/?abcde12345", "ftp://1fichier.com/?abcde12345", "magnet:?xt=urn:btih:abcde12345",
        ] {
            assert!(!handles(u), "{u}");
        }
        assert_eq!(id_of("https://dl4free.com/?abcde12345&af=1#x"), Some("abcde12345"));
    }

    #[test]
    fn pages() {
        // The comparison table of every page says "Captcha": not one.
        let wait = r#"<span class="tier-name">a &amp; b.zip</span><td>Ads / Captcha</td><a href="https://1fichier.com/login.pl">x</a><script>var ct = 60; function ctt(){}</script>"#;
        assert_eq!(read(200, wait), Page::Wait(60));
        assert_eq!(name_in(wait), "a & b.zip");
        assert_eq!(name_in(r#"<span class="tier-name">..\..\x.exe</span>"#), "x.exe");
        let done = r#"<a href="https://1fichier.com">1</a> <a href="https://img.1fichier.com/abcdefg">i</a> <a href="https://a-7.1fichier.com/c1294157514" style="x" class="ok">Start your download</a>"#;
        assert_eq!(read(200, done), Page::Link("https://a-7.1fichier.com/c1294157514".into()));
        assert_eq!(read(200, r#"<a href="https://evil.example/c1294157514">x</a>"#), Page::No(UNKNOWN));
        assert_eq!(read(404, "<html></html>"), Page::No(GONE));
        assert_eq!(read(200, r#"<input type="password" name="pass"/><script>var ct = 60;</script>"#), Page::No(crate::debrid::NEEDS_PASSWORD));
        // After a few downloads.
        assert_eq!(read(200, "you must wait between downloads. <br>You must wait 33 minutes or <script>var ct = 33*60;</script>"), Page::Wait(1980));
        assert_eq!(read(200, "you must wait between downloads. You must wait 5 minutes"), Page::Busy(300));
        assert_eq!(countdown("var ct = x*60;"), None);
        assert_eq!(read(200, "Without subscription, you can only download one file at a time"), Page::Busy(300));
        assert_eq!(read(200, "you need a subscription"), Page::No(SUBSCRIBERS));
        assert_eq!(read(200, r#"<div class="cf-turnstile"></div>"#), Page::No(CAPTCHA));
    }
}
