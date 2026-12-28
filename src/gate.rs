//! Decides which requests may enter a box, and what the box and the browser learn of each other.
//! To a browser, all ports of this machine are one site: it sends the cookies of one to every other,
//! so each box is offered the keys of all boxes.

use hyper::{
    HeaderMap, Method, Uri,
    header::{
        CACHE_CONTROL, CONNECTION, CONTENT_SECURITY_POLICY, COOKIE, HOST, HeaderName, HeaderValue,
        LOCATION, ORIGIN, REFERER, REFERRER_POLICY, SET_COOKIE, UPGRADE, X_FRAME_OPTIONS,
    },
};

use crate::{links::Key, name::BoxName};

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Enter,
    /// The link from the chat. The browser stores the key and goes on without it in the address.
    Remember {
        cookie: String,
        then: String,
    },
    Refuse(Reason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    NoKey,
    /// Sent by a page of another box.
    OtherPage,
}

/// `names` are those of this door, with its port. A public website can make its own name lead here,
/// and would be this page to the browser. It has no use for that without the key, but links stay in
/// chats for long.
pub fn judge(
    names: &[String],
    name: &BoxName,
    key: &Key,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Verdict {
    let asked_for = headers.get(HOST).map(HeaderValue::as_bytes).unwrap_or_default();
    if !names.iter().any(|it| it.as_bytes().eq_ignore_ascii_case(asked_for)) {
        return Verdict::Refuse(Reason::NoKey);
    }
    if *method == Method::GET
        && let Some(then) = without_key(uri, key)
    {
        // Strict: other websites cannot make the browser send it at all.
        let cookie = format!(
            "{}={}; Path=/; Max-Age=34560000; HttpOnly; SameSite=Strict",
            cookie_name(name),
            key.as_str()
        );
        return Verdict::Remember { cookie, then };
    }
    if !has_cookie(headers, &cookie_name(name), key) {
        return Verdict::Refuse(Reason::NoKey);
    }
    // Pages of other boxes count as the same site, so the browser adds the key to their requests
    // too. They can keep quiet about who asks, but they cannot pretend to be this page. Whoever
    // keeps quiet gets the start page only, which a page of another box can neither read nor show.
    let is_start = *method == Method::GET && uri.path() == "/" && uri.query().is_none();
    match asked_by_this_page(headers) {
        Some(true) => Verdict::Enter,
        None if is_start => Verdict::Enter,
        _ => Verdict::Refuse(Reason::OtherPage),
    }
}

/// The box sees a local visitor without cookies. Development servers refuse unknown host names, and
/// nobody can tell whose the cookies are.
pub fn for_box(headers: &mut HeaderMap, port_in_box: u16) {
    let is_websocket = asks_for_websocket(headers);
    remove(headers, CONCERN_ONE_CONNECTION);
    headers.remove(COOKIE);
    // It names a host that the box does not know.
    headers.remove(REFERER);
    if is_websocket {
        headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
    }
    let host = format!("127.0.0.1:{port_in_box}");
    if headers.contains_key(ORIGIN) {
        headers.insert(ORIGIN, value(&format!("http://{host}")));
    }
    headers.insert(HOST, value(&host));
}

/// Pages of other boxes can neither show nor read the answer. No copy of it outlives the box.
pub fn for_browser(headers: &mut HeaderMap, port_in_box: u16) {
    remove(headers, CONCERN_ONE_CONNECTION);
    headers.remove(SET_COOKIE);
    let here = format!("http://127.0.0.1:{port_in_box}");
    let path = headers.get(LOCATION).and_then(|it| it.to_str().ok()?.strip_prefix(&here));
    if let Some(path) = path.filter(|it| it.is_empty() || it.starts_with('/')) {
        let path = value(&local(path));
        headers.insert(LOCATION, path);
    }
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    // It would overrule the one above. Of several, the browser obeys all.
    headers.append(CONTENT_SECURITY_POLICY, HeaderValue::from_static("frame-ancestors 'self'"));
    headers.insert(RESOURCE_POLICY, HeaderValue::from_static("same-origin"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // `judge` depends on it.
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("same-origin"));
}

/// The only other protocol that gets through.
pub fn asks_for_websocket(headers: &HeaderMap) -> bool {
    headers.get(UPGRADE).is_some_and(|it| it.as_bytes().eq_ignore_ascii_case(b"websocket"))
}

const RESOURCE_POLICY: HeaderName = HeaderName::from_static("cross-origin-resource-policy");

/// Between the browser and agentbako, or between agentbako and the box, but not both.
const CONCERN_ONE_CONNECTION: &[&str] =
    &["connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "upgrade"];

fn remove(headers: &mut HeaderMap, names: &[&str]) {
    for name in names {
        headers.remove(*name);
    }
}

/// Only for text that came out of a header or an address.
fn value(text: &str) -> HeaderValue {
    HeaderValue::from_str(text).unwrap_or(HeaderValue::from_static("/"))
}

fn cookie_name(name: &BoxName) -> String {
    format!("agentbako-{name}")
}

/// The rest of the address, if it carries the right key. An app may have a `key` of its own.
fn without_key(uri: &Uri, key: &Key) -> Option<String> {
    let is_key = |part: &&str| part.strip_prefix("key=").is_some_and(|it| key.is(it.as_bytes()));
    let query = uri.query()?;
    query.split('&').find(is_key)?;
    let rest: Vec<_> = query.split('&').filter(|part| !is_key(part)).collect();
    let path = local(uri.path());
    Some(if rest.is_empty() { path } else { format!("{path}?{}", rest.join("&")) })
}

/// Two slashes at the start would lead to another website.
fn local(path: &str) -> String {
    format!("/{}", path.trim_start_matches(['/', '\\']))
}

/// A page can add a cookie of the same name for part of the addresses. That must not lock the owner
/// out, so any of them may be the right one. Nor must one that is no plain text.
fn has_cookie(headers: &HeaderMap, name: &str, key: &Key) -> bool {
    let mut cookies =
        headers.get_all(COOKIE).iter().flat_map(|it| it.as_bytes().split(|&it| it == b';'));
    cookies.any(|it| {
        let value = it.trim_ascii().strip_prefix(name.as_bytes());
        value.and_then(|it| it.strip_prefix(b"=")).is_some_and(|it| key.is(it))
    })
}

/// None if the browser does not say who asks. It names the page in Origin when a request changes
/// something or opens a WebSocket, and otherwise in Referer.
fn asked_by_this_page(headers: &HeaderMap) -> Option<bool> {
    let host = headers.get(HOST)?;
    let own = [b"http://", host.as_bytes()].concat();
    let own_page = [&own[..], b"/"].concat();
    if headers.contains_key(ORIGIN) {
        return Some(headers.get_all(ORIGIN).iter().all(|it| it.as_bytes() == own));
    }
    let mut pages = headers.get_all(REFERER).iter().peekable();
    pages.peek()?;
    Some(pages.all(|it| it.as_bytes().starts_with(&own_page)))
}
