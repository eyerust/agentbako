use agentbako::release::{Build, Offer, Version, offer};

const V1: Version = Version { major: 0, minor: 1, patch: 0 };
const V2: Version = Version { major: 0, minor: 2, patch: 0 };

#[test]
fn a_release_only_moves_forward() {
    assert_eq!(offer(Build { version: V1, is_dev: false }, V2), Offer::Newer(V2));
    assert_eq!(offer(Build { version: V2, is_dev: false }, V1), Offer::None);
}

#[test]
fn a_dev_build_is_only_replaced_after_asking_even_by_an_older_release() {
    assert_eq!(offer(Build { version: V2, is_dev: true }, V1), Offer::LeaveDev(V1));
}

#[test]
fn a_version_is_three_numbers_with_or_without_a_letter() {
    assert_eq!("v0.2.0".parse::<Version>().unwrap(), V2);
    assert!("0.10.0".parse::<Version>().unwrap() > "0.9.9".parse().unwrap());
    for text in ["0.2", "0.2.0-rc1", "latest", ""] {
        assert!(text.parse::<Version>().is_err(), "{text}");
    }
}
