//! What `sign` and `publish` point out before anything becomes public.

use agentbako::private::{Added, Kind, Known, Match, Place};

fn known() -> Known {
    Known::new(
        &["28100 0123456789abcdef0123456789abcdef".parse().unwrap()],
        Some("/var/home/ada"),
        &["workshop".into(), "workshop.example.ts.net".into()],
        Some("ada"),
    )
}

fn search(place: Place, text: &str) -> Vec<Match> {
    known().search(&Added { commit: "c41d09be72", place, text: text.as_bytes() })
}

fn kinds(text: &str) -> Vec<Kind> {
    let place = Place::Line { file: "notes.md".into(), number: 14 };
    search(place, text).into_iter().map(|it| it.kind).collect()
}

#[test]
fn a_link_to_a_box_is_found_and_its_key_is_not_shown() {
    let text = "see http://pc:28100/?key=0123456789abcdef0123456789abcdef";
    let Match { kind, excerpt, .. } = search(Place::Message, text).remove(0);
    assert_eq!(kind, Kind::LinkKey);
    assert!(!excerpt.contains("0123456789"), "{excerpt}");
}

#[test]
fn a_short_user_name_is_only_found_as_a_word_of_its_own() {
    assert_eq!(kinds("ask ada about it"), [Kind::User]);
    assert_eq!(kinds("Canada has adapters"), []);
}

#[test]
fn logins_are_found_by_their_format_and_never_shown() {
    for (name, login) in [
        ("an Anthropic login", format!("sk-ant-oat01-{}", "a1B2".repeat(10))),
        ("a GitHub login", format!("gho_{}", "a1B2".repeat(9))),
        ("a private key", ["-----BEGIN OPENSSH ", "PRIVATE KEY-----"].concat()),
        ("a password in an address", "hunter2".into()),
    ] {
        let text = match name {
            "a password in an address" => format!("postgres://me:{login}@db/x"),
            _ => format!("token = \"{login}\""),
        };
        let found = search(Place::Message, &text);
        assert_eq!(found[0].kind, Kind::Secret(name));
        assert!(!found[0].excerpt.contains(&login), "{}", found[0].excerpt);
    }
}

#[test]
fn two_logins_in_one_line_are_both_masked() {
    let logins = [format!("ghp_{}", "a1B2".repeat(9)), format!("hf_{}", "c3D4".repeat(9))];
    let found = search(Place::Message, &logins.join(" "));
    assert_eq!(found.len(), 2);
    for it in found {
        assert!(!it.excerpt.contains("a1B2") && !it.excerpt.contains("c3D4"), "{}", it.excerpt);
    }
}

#[test]
fn an_image_is_not_searched_for_short_names_but_for_everything_else() {
    let binary = |text: &str| [b"\xff\x00 ", text.as_bytes(), b" \xfe"].concat();
    let kinds = |text: &str| -> Vec<Kind> {
        let place = Place::Line { file: "photo.jpg".into(), number: 1 };
        let text = binary(text);
        known()
            .search(&Added { commit: "a", place, text: &text })
            .into_iter()
            .map(|it| it.kind)
            .collect()
    };
    assert_eq!(kinds("ada"), []);
    assert_eq!(kinds("/home/ada/photo.xcf"), [Kind::Home]);
}

#[test]
fn a_file_for_logins_is_found_by_its_name_but_an_example_of_one_is_not() {
    let kinds = |file: &str| -> Vec<Kind> {
        let found = search(Place::Name { file: file.into() }, file);
        found.into_iter().map(|it| it.kind).collect()
    };
    assert_eq!(kinds("app/.env"), [Kind::File]);
    assert_eq!(kinds("app/.env.production"), [Kind::File]);
    assert_eq!(kinds("app/.env.example"), []);
}

#[test]
fn a_login_inside_another_match_leaves_nothing_of_it_visible() {
    let text = format!("postgres://me:ghp_{}!extra@db", "a1B2".repeat(9));
    for it in search(Place::Message, &text) {
        assert!(!it.excerpt.contains("extra") && !it.excerpt.contains("a1B2"), "{}", it.excerpt);
    }
    let file = "logs/0123456789abcdef0123456789abcdef.txt";
    let found = search(Place::Line { file: file.into(), number: 1 }, "ada");
    assert_eq!(found[0].place, Place::Line { file: "logs/••••••.txt".into(), number: 1 });
}

#[test]
fn names_are_found_between_quotation_marks_and_dashes_of_every_kind() {
    assert_eq!(kinds("“ada” — workshop—"), [Kind::Machine, Kind::User]);
}

#[test]
fn a_login_in_a_header_is_found_but_not_every_mention_of_one() {
    let login = Kind::Secret("a login in a header");
    assert_eq!(kinds("Authorization: Basic dXNlcjpwYXNz"), [login]);
    assert_eq!(kinds(r#""authorization": "bearer ABCDEFGHIJKL""#), [login]);
    assert_eq!(kinds(r"Authorization:\tBearer ABCDEFGHIJKL"), [login]);
    for text in ["Basic authentication/authorization", "Authorization: Bearer $TOKEN"] {
        assert_eq!(kinds(text), [], "{text}");
    }
}

#[test]
fn a_placeholder_is_no_password() {
    for text in ["https://$USER:$TOKEN@host", "https://me:<token>@host", "https://me:{token}@host"]
    {
        assert_eq!(kinds(text), [], "{text}");
    }
}

#[test]
fn many_beginnings_of_a_key_without_an_end_are_searched_quickly() {
    let start = ["-----BEGIN PRIVATE ", "KEY-----!"].concat();
    let started = std::time::Instant::now();
    assert_eq!(kinds(&start.repeat(50_000)), [Kind::Secret("a private key")]);
    assert!(started.elapsed().as_secs() < 10);
}

#[test]
fn a_very_long_line_is_searched_quickly() {
    let started = std::time::Instant::now();
    assert_eq!(kinds(&"/home/ada ".repeat(100_000)), [Kind::Home]);
    assert!(started.elapsed().as_secs() < 10);
}
