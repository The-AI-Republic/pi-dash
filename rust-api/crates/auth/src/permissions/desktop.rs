#![forbid(unsafe_code)]

//! Desktop-session gate (`managed_runner/permissions.py::IsDesktopSession`
//! over `ee/authentication/desktop.py::request_is_desktop`).
//!
//! Three provisioning endpoints are desktop-only (machine enrollment, the
//! agent model profile, the agent model token): "is authenticated" is not a
//! strong enough gate for handing a browser tab those secrets. CE marks
//! desktop sessions with the session key `pidash_client = "desktop"` at
//! sign-in; the cloud overlay replaces the check with the OIDC `client`
//! claim (an F-10 seam). A missing session, a missing key, or a broken
//! session store is "not desktop" — the broad `except` in Python fails
//! closed here too.

/// Legacy session key kept for reading sessions created before P6 step 2.
pub const DESKTOP_SESSION_KEY: &str = "pidash_client";
/// Current session key under the Open Dash name. New desktop sessions write
/// this key; readers accept both [`DESKTOP_SESSION_KEY_OPEN_DASH`] and
/// [`DESKTOP_SESSION_KEY`] (rename design §5 P6).
pub const DESKTOP_SESSION_KEY_OPEN_DASH: &str = "opendash_client";

/// The stored desktop marker of a session's data, under either key. The
/// Open Dash one wins when it holds a string; anything else there (null, a
/// number) does not hide [`DESKTOP_SESSION_KEY`].
pub fn desktop_session_value(data: &serde_json::Value) -> Option<&str> {
    [DESKTOP_SESSION_KEY_OPEN_DASH, DESKTOP_SESSION_KEY]
        .into_iter()
        .find_map(|key| data.get(key).and_then(serde_json::Value::as_str))
}
/// Session value marking the desktop app.
pub const DESKTOP_CLIENT: &str = "desktop";

/// Mirror of `request_is_desktop`: `session_value` is the stored
/// `DESKTOP_SESSION_KEY` value (`None` when the session is missing, the key
/// absent, or the store broken).
pub fn is_desktop_session(authenticated: bool, session_value: Option<&str>) -> bool {
    if !authenticated {
        return false;
    }
    matches!(session_value, Some(value) if value == DESKTOP_CLIENT)
}

/// Overlay seam for `ee/authentication/desktop.py::request_is_desktop`.
///
/// The inputs are data, not a request: the caller extracts whatever its
/// build's check needs (the CE session value, the cloud OIDC `client`
/// claim) and the gate decides. The default implementation is the CE
/// session-key check; the private crate replaces the gate, never the
/// callers.
pub trait DesktopGate {
    fn is_desktop(&self, authenticated: bool, session_value: Option<&str>) -> bool {
        is_desktop_session(authenticated, session_value)
    }
}

/// CE gate: the session-key check, unchanged.
pub struct SessionDesktopGate;

impl DesktopGate for SessionDesktopGate {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_desktop_value_passes() {
        assert!(is_desktop_session(true, Some("desktop")));
        assert!(!is_desktop_session(true, Some("browser")));
        assert!(!is_desktop_session(true, Some("")));
        assert!(!is_desktop_session(true, None));
    }

    /// Rename P6: the marker is read under either key, the new one first.
    #[test]
    fn session_value_reads_either_key() {
        use serde_json::json;
        assert_eq!(
            desktop_session_value(&json!({"pidash_client": "desktop"})),
            Some("desktop")
        );
        assert_eq!(
            desktop_session_value(&json!({"opendash_client": "desktop"})),
            Some("desktop")
        );
        assert_eq!(
            desktop_session_value(
                &json!({"opendash_client": "browser", "pidash_client": "desktop"})
            ),
            Some("browser")
        );
        assert_eq!(
            desktop_session_value(&json!({"opendash_client": null, "pidash_client": "desktop"})),
            Some("desktop")
        );
        assert_eq!(desktop_session_value(&json!({"other": "desktop"})), None);
        assert_eq!(desktop_session_value(&json!({"pidash_client": 1})), None);
    }

    #[test]
    fn anonymous_never_desktop() {
        assert!(!is_desktop_session(false, Some("desktop")));
    }

    #[test]
    fn default_gate_is_the_session_check() {
        let gate = SessionDesktopGate;
        assert!(gate.is_desktop(true, Some("desktop")));
        assert!(!gate.is_desktop(true, None));
        assert!(!gate.is_desktop(false, Some("desktop")));
    }

    /// The overlay replaces the gate (e.g. with the OIDC `client` claim);
    /// callers behind the trait see the replacement without changing.
    struct ClaimDesktopGate;

    impl DesktopGate for ClaimDesktopGate {
        fn is_desktop(&self, authenticated: bool, session_value: Option<&str>) -> bool {
            authenticated && matches!(session_value, Some("desktop-oidc"))
        }
    }

    #[test]
    fn replacement_gate_wins_behind_the_trait() {
        let gate = ClaimDesktopGate;
        assert!(gate.is_desktop(true, Some("desktop-oidc")));
        assert!(!gate.is_desktop(true, Some("desktop")));
    }
}
