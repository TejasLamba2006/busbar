use busbar_resilience::netguard::{is_private_ip, parse_ip};
use std::net::IpAddr;

// go: internal/netguard/netguard_test.go::TestIsPrivateOrReserved
#[test]
fn go_is_private_or_reserved() {
    for address in [
        "127.0.0.1",
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "0.0.0.0",
        "224.0.0.1",
        "100.100.100.200",
        "100.64.0.1",
        "192.0.0.192",
        "198.18.0.1",
        "::1",
        "fe80::1",
        "2001:db8::1",
    ] {
        assert!(is_private_ip(address.parse().unwrap()), "{address}");
    }
    for address in [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "100.63.255.255",
        "100.128.0.1",
        "2606:4700::1111",
    ] {
        assert!(!is_private_ip(address.parse().unwrap()), "{address}");
    }
}

// go: internal/netguard/netguard_test.go::TestParseIP_StripsZone
#[test]
fn go_parse_ip_strips_zone() {
    for (host, expected) in [
        ("127.0.0.1", "127.0.0.1"),
        ("::1", "::1"),
        ("::1%lo", "::1"),
        ("fd00:ec2::254%eth0", "fd00:ec2::254"),
        ("::1%", "::1"),
    ] {
        assert_eq!(parse_ip(host).unwrap().to_string(), expected);
    }
    for host in ["example.com", "", "not-an-ip"] {
        assert!(parse_ip(host).is_none());
    }
}

// go: internal/netguard/netguard_test.go::TestParseIP_ZonedAddressKeepsItsVerdict
#[test]
fn go_parse_ip_zoned_address_keeps_its_verdict() {
    for host in ["::1%lo", "fd00:ec2::254%eth0", "fe80::1%eth0"] {
        assert!(is_private_ip(parse_ip(host).unwrap()));
    }
    let public: IpAddr = parse_ip("2606:4700::1111%eth0").unwrap();
    assert!(!is_private_ip(public));
}
