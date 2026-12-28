//! Whom a link lets in. `tests/vm.rs` opens links to real boxes.

use std::{collections::BTreeSet, net::IpAddr};

use agentbako::{
    config::Settings,
    gate::{Reason, Verdict, for_box, for_browser, judge},
    links::{Key, LinkHost, Links, Page, Ports},
    name::BoxName,
    proxy::addresses,
};
use hyper::{
    HeaderMap, Method,
    header::{HeaderName, HeaderValue},
};

const KEY: &str = "0123456789abcdef0123456789abcdef";
const OTHER_KEY: &str = "ffffffffffffffffffffffffffffffff";
/// What the browser sends once the owner opened a link to each of two boxes.
const BOTH_COOKIES: (&str, &str) = (
    "cookie",
    "agentbako-demo=0123456789abcdef0123456789abcdef; session=of-some-app; agentbako-evil=ffffffffffffffffffffffffffffffff",
);
const HOST: (&str, &str) = ("host", "bazzite.example.ts.net:28100");
/// What a browser adds when the page itself asks for something.
const OWN_PAGE: (&str, &str) = ("referer", "http://bazzite.example.ts.net:28100/");

fn demo() -> (BoxName, Links) {
    ("demo".parse().unwrap(), format!("28100 {KEY}").parse().unwrap())
}

fn headers(list: &[(&str, &str)]) -> HeaderMap {
    let header = |(name, value): &(&str, &str)| {
        (name.parse::<HeaderName>().unwrap(), HeaderValue::from_bytes(value.as_bytes()).unwrap())
    };
    list.iter().map(header).collect()
}

fn ask(method: Method, address: &str, list: &[(&str, &str)]) -> Verdict {
    let (name, links) = demo();
    judge(
        &[HOST.1.to_owned()],
        &name,
        &links.key,
        &method,
        &address.parse().unwrap(),
        &headers(list),
    )
}

#[test]
fn the_link_from_the_chat_lets_the_browser_in_and_hides_the_key() {
    let Verdict::Remember { cookie, then } = ask(Method::GET, &format!("/?key={KEY}"), &[HOST])
    else {
        panic!("not let in");
    };
    assert_eq!(then, "/");
    assert!(
        cookie.contains(KEY) && cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict")
    );

    assert_eq!(ask(Method::GET, "/", &[HOST, BOTH_COOKIES]), Verdict::Enter);
    assert_eq!(ask(Method::GET, "/api/diff", &[HOST, BOTH_COOKIES, OWN_PAGE]), Verdict::Enter);
}

#[test]
fn without_the_key_of_this_very_box_nobody_gets_in() {
    let refused = Verdict::Refuse(Reason::NoKey);
    let of_other_box = format!("agentbako-demo={OTHER_KEY}");

    assert_eq!(ask(Method::GET, "/", &[HOST]), refused);
    assert_eq!(ask(Method::GET, &format!("/?key={OTHER_KEY}"), &[HOST]), refused);
    assert_eq!(ask(Method::GET, "/", &[HOST, ("cookie", &of_other_box)]), refused);
}

/// difit shows another diff after a mere GET, so a hostile box could hide changes from a review. A
/// page can keep quiet about who asks, but it cannot pretend to be another page.
#[test]
fn a_page_of_another_box_cannot_even_ask_for_anything_but_the_start_page() {
    let refused = Verdict::Refuse(Reason::OtherPage);
    let other = ("referer", "http://bazzite.example.ts.net:28102/");
    let similar = ("referer", "http://bazzite.example.ts.net:28100.evil.example/");

    for address in ["/api/diff?base=a&target=b", "/?base=a", "//", "/api/heartbeat"] {
        assert_eq!(ask(Method::GET, address, &[HOST, BOTH_COOKIES]), refused, "{address}");
        assert_eq!(ask(Method::GET, address, &[HOST, BOTH_COOKIES, other]), refused);
        assert_eq!(ask(Method::GET, address, &[HOST, BOTH_COOKIES, similar]), refused);
        assert_eq!(ask(Method::GET, address, &[HOST, BOTH_COOKIES, OWN_PAGE, other]), refused);
    }
    assert_eq!(ask(Method::POST, "/", &[HOST, BOTH_COOKIES]), refused);
}

#[test]
fn a_cookie_that_another_page_planted_does_not_lock_the_owner_out() {
    for planted in ["agentbako-demo=planted", "accent=é", "=", "agentbako-demo"] {
        let cookies = format!("{planted}; agentbako-demo={KEY}");
        assert_eq!(ask(Method::GET, "/", &[HOST, ("cookie", &cookies)]), Verdict::Enter);
    }
}

/// A public website can make its own name lead to this machine. With a link that leaked, it could
/// then act as the page itself.
#[test]
fn a_link_works_only_under_the_name_of_this_machine() {
    let refused = Verdict::Refuse(Reason::NoKey);
    let link = format!("/?key={KEY}");
    for name in ["evil.example:28100", "bazzite.example.ts.net:28102", "bazzite.example.ts.net"] {
        assert_eq!(ask(Method::GET, &link, &[("host", name)]), refused, "{name}");
    }
    assert_eq!(ask(Method::GET, &link, &[]), refused);
    let capitals = [("host", "Bazzite.example.ts.net:28100")];
    assert!(matches!(ask(Method::GET, &link, &capitals), Verdict::Remember { .. }));
}

#[test]
fn a_link_never_leads_to_another_website() {
    for address in ["//evil.example/", "///evil.example/"] {
        let verdict = ask(Method::GET, &format!("{address}?key={KEY}"), &[HOST]);
        let Verdict::Remember { then, .. } = verdict else { panic!("not let in") };
        assert_eq!(then, "/evil.example/");
    }
}

#[test]
fn links_never_open_at_localhost_or_in_every_network() {
    let at = |host: &str| addresses(&LinkHost::try_from(host.to_owned()).unwrap());

    assert!(at("localhost").is_err() && at("127.0.0.1").is_err() && at("0.0.0.0").is_err());
    assert_eq!(at("100.64.1.1").unwrap(), ["100.64.1.1".parse::<IpAddr>().unwrap()]);
}

#[test]
fn every_key_is_new() {
    let keys: BTreeSet<_> = (0..100).map(|_| Key::new().unwrap().as_str().to_owned()).collect();
    assert!(keys.len() == 100 && keys.iter().all(|it| it.len() == 32));
}

/// The browser adds the right key even if a page of another box asks, because only the port differs.
#[test]
fn a_page_of_another_box_cannot_change_anything_with_the_key_in_the_owners_browser() {
    let elsewhere = [
        // Another box, and the same host without a port.
        "http://bazzite.example.ts.net:28102",
        "http://bazzite.example.ts.net",
        "null",
    ];
    for origin in elsewhere {
        let headers = [HOST, BOTH_COOKIES, ("origin", origin)];
        let verdict = ask(Method::POST, "/api/open-in-editor", &headers);
        assert_eq!(verdict, Verdict::Refuse(Reason::OtherPage), "{origin}");
    }

    let own = [HOST, BOTH_COOKIES, ("origin", "http://bazzite.example.ts.net:28100")];
    assert_eq!(ask(Method::POST, "/api/comments", &own), Verdict::Enter);
}

#[test]
fn an_app_can_have_a_key_of_its_own_in_the_address() {
    assert_eq!(
        ask(Method::GET, "/song?key=c-minor", &[HOST, BOTH_COOKIES, OWN_PAGE]),
        Verdict::Enter
    );

    let both = ask(Method::GET, &format!("/song?page=2&key={KEY}&key=c-minor"), &[HOST]);
    assert!(
        matches!(&both, Verdict::Remember { then, .. } if then == "/song?page=2&key=c-minor"),
        "{both:?}"
    );
}

/// Browsers send the cookies of all ports of a host to each of them, whoever set them.
#[test]
fn a_box_sees_no_cookies_so_it_learns_no_keys_or_logins_of_others() {
    let origin = ("origin", "http://bazzite.example.ts.net:28100");
    let mut headers = headers(&[HOST, BOTH_COOKIES, origin, OWN_PAGE]);

    for_box(&mut headers, 4966);

    assert!(!headers.contains_key("cookie") && !headers.contains_key("referer"));
    // Development servers such as Vite refuse host names they do not know.
    assert_eq!(headers["host"], "127.0.0.1:4966");
    assert_eq!(headers["origin"], "http://127.0.0.1:4966");
}

#[test]
fn a_page_cannot_set_cookies_be_shown_inside_another_or_outlive_its_box() {
    let mut headers = headers(&[
        ("set-cookie", "agentbako-demo=stolen; Path=/"),
        ("location", "http://127.0.0.1:4966/start"),
        ("content-security-policy", "frame-ancestors *"),
    ]);

    for_browser(&mut headers, 4966);

    assert!(!headers.contains_key("set-cookie"));
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "same-origin");
    assert_eq!(headers["location"], "/start");
    assert_eq!(headers["x-frame-options"], "SAMEORIGIN");
    let policies: Vec<_> = headers.get_all("content-security-policy").iter().collect();
    assert_eq!(policies, ["frame-ancestors *", "frame-ancestors 'self'"]);
    assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
}

#[test]
fn boxes_never_share_ports_and_avoid_those_of_other_programs() {
    let taken_by_a_game = 28103;
    let is_free = |port| port != taken_by_a_game;

    let first = Ports::next(None, &[], is_free).unwrap();
    let second = Ports::next(Some(first), &[first], is_free).unwrap();

    assert_eq!([first.of(Page::Review), first.of(Page::Preview)], [28100, 28101]);
    assert_eq!([second.of(Page::Review), second.of(Page::Preview)], [28104, 28105]);
}

/// A tab of a removed box that is still open would otherwise control the next box.
#[test]
fn ports_of_a_removed_box_come_back_only_after_all_others() {
    let mut last = None;
    let turns = (0..51).map(|_| {
        last = Ports::next(last, &[], |_| true);
        last.unwrap().of(Page::Review)
    });
    let turns: Vec<_> = turns.collect();

    assert_eq!(turns[..3], [28100, 28102, 28104]);
    assert_eq!(turns[49..], [28198, 28100]);
}

#[test]
fn agents_get_finished_links_to_copy() {
    let (name, links) = demo();
    let settings: Settings = toml::from_str("[links]\nhost = \"bazzite.example.ts.net\"").unwrap();

    let layer = links.layer(&name, &settings.links.host.unwrap());

    let review = format!("[Review demo](http://bazzite.example.ts.net:28100/?key={KEY})");
    let preview = format!("[Preview demo](http://bazzite.example.ts.net:28101/?key={KEY})");
    assert!(layer.rules.contains(&review) && layer.rules.contains(&preview), "{}", layer.rules);
}

#[test]
fn links_are_off_by_default_and_need_a_plain_name() {
    assert_eq!(Settings::default().links.host, None);
    for host in ["http://bazzite", "bazzite:28100", "bazzite/", ""] {
        let text = format!("[links]\nhost = \"{host}\"");
        assert!(toml::from_str::<Settings>(&text).is_err(), "{host}");
    }
}
