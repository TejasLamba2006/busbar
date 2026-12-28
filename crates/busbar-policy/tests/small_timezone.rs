use busbar_policy::schedule::{iana_zone_for_windows_zone, load_location, local_timezone};

// go: internal/schedule/timezone_windows_test.go::TestRegistryTimeZoneTranslatesToAResolvableZone
#[test]
fn windows_zone_translation_returns_loadable_iana_zone() {
    let zone = iana_zone_for_windows_zone("SE Asia Standard Time").expect("known Windows zone");
    assert!(load_location(&zone).is_some());
}

// go: internal/schedule/timezone_windows_test.go::TestLocalTimezoneOnWindowsIsResolvable
#[test]
fn local_timezone_is_usable() {
    let name = local_timezone();
    assert!(!name.is_empty());
    assert_ne!(name, "Local");
    assert!(load_location(&name).is_some(), "{name}");
}
