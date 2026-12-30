//! The hosted cloud answers on two addresses since the Open Dash rename: the
//! `pidash` host computers signed in to before it, and the `opendash` host
//! used since. They are one server with one set of accounts and tokens, so a
//! computer bound to either must accept the other.
//!
//! Mirrored in `desktop/src-tauri/src/daemon.rs` and
//! `apps/web_new/src/features/runners/runtime/sync.ts`.

/// `[current, before the rename]`, per deployment.
const RENAMED_HOSTS: [[&str; 2]; 2] = [
    ["opendash.airepublic.com", "pidash.airepublic.com"],
    ["testopendash.airepublic.com", "testpidash.airepublic.com"],
];

/// The other address of the hosted cloud at `host`, if it has one.
pub fn other_host(host: &str) -> Option<&'static str> {
    RENAMED_HOSTS.iter().find_map(|[new, old]| {
        if host.eq_ignore_ascii_case(new) {
            Some(*old)
        } else if host.eq_ignore_ascii_case(old) {
            Some(*new)
        } else {
            None
        }
    })
}

/// Whether two cloud URLs name the same cloud: equal apart from a trailing
/// `/`, or the two `https` addresses of one hosted cloud.
pub fn same_cloud(a: &str, b: &str) -> bool {
    let a = a.trim().trim_end_matches('/');
    let b = b.trim().trim_end_matches('/');
    if a == b {
        return true;
    }
    match (a.strip_prefix("https://"), b.strip_prefix("https://")) {
        (Some(a), Some(b)) => other_host(a).is_some_and(|other| b.eq_ignore_ascii_case(other)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_hosted_addresses_are_one_cloud() {
        let new = "https://opendash.airepublic.com";
        let old = "https://pidash.airepublic.com/";
        assert!(same_cloud(new, old));
        assert!(same_cloud(old, new));
        assert!(same_cloud(
            "https://testopendash.airepublic.com",
            "https://testpidash.airepublic.com"
        ));
    }

    #[test]
    fn other_clouds_stay_different() {
        let new = "https://opendash.airepublic.com";
        for other in [
            "https://testpidash.airepublic.com",
            "https://testopendash.airepublic.com",
            "http://pidash.airepublic.com",
            "https://pidash.airepublic.com:8443",
            "https://pidash.airepublic.com.evil.test",
            "https://pidash.example.com",
        ] {
            assert!(!same_cloud(new, other), "{other}");
        }
        assert!(same_cloud("https://a.test/", "https://a.test"));
    }
}
