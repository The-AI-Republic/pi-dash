//! Vendored email templates stay byte-identical to the frozen reviewed
//! text (NEWPIDASH-376; re-baselined by the NEWPIDASH-455 P5 server-text
//! rename). The builder no longer ships `apps/api`, so the 12
//! `apps/api/templates/emails/` files were copied to
//! `rust-api/templates/emails/` and the `include_str!` embeds repointed
//! there. This module pins both halves: each vendored file hashes to the
//! frozen sha256 recorded below, and each embedded const equals its
//! vendored file (the one `live` const that is private to its module is
//! pinned by the wiring test inside `tasks_mail::live` instead).
//!
//! The P5 rename is the only sanctioned reason these hashes change: the
//! pre-rename Django bytes live in git history (`apps/api/templates/` at
//! the NEWPIDASH-376 copy commit), and every post-rename byte is covered
//! by the P5 text-rewrites review.

use sha2::{Digest, Sha256};

/// `(vendored path under rust-api/templates/emails/, frozen sha256)`.
/// Hashes recorded from `apps/api/templates/emails/` at copy time.
const TEMPLATES: [(&str, &str); 12] = [
    (
        "auth/magic_signin.html",
        "829ac53d240f6dad42965370803a2d8057b675006314039cc5012b21cb10e2fa",
    ),
    (
        "auth/forgot_password.html",
        "bbeda59cf91ca700546699784d2e99457aac15ba29bac949e6b7b4bfcdcc5804",
    ),
    (
        "user/email_updated.html",
        "9597e4372e191f9d3fb1b37f909376b53b56edcc184cbd61b9ceb1b4b8ff20a9",
    ),
    (
        "exports/analytics.html",
        "5fd09725345f3731438bfe9f5ea4499254f4b32acfd861b2bb10ba047b0db2a5",
    ),
    (
        "notifications/issue-updates.html",
        "3f9fd5d9f55e0829576a202cc3c9e3a49c80329f4643ccffefb8ebc075922fd4",
    ),
    (
        "user/user_activation.html",
        "f2213f8e217913949e96fecec3dc784b312bc4c447581c8199e1d0c653c369d6",
    ),
    (
        "user/user_deactivation.html",
        "697dbb1aab8231aea352feadc983e51a02538df1e315f02530b8ba7db3de4c0e",
    ),
    (
        "notifications/project_addition.html",
        "17f5e8d6187660d351dfef6053d01d28b8e6c5e9c8c8ff0ac5584185c59001da",
    ),
    (
        "invitations/workspace_invitation.html",
        "2cc1be96a9afdc8f245c82d83928a2de698179e8e96033bfc3207606ee5ef630",
    ),
    (
        "invitations/project_invitation.html",
        "95d5ba819b2cb5474db57a145c6889e4e2f53edf1377769612879d36bc26810b",
    ),
    (
        "notifications/webhook-deactivate.html",
        "efd9d472e49b2449b4e010e27b9edc2a279db8c8cee9871a570831fec8422a2c",
    ),
    (
        "test_email.html",
        "8884f88ca102b76ba056d587d9fc330caa370fe3c120331fdc3f29e27fa8ec07",
    ),
];

fn vendored(rel: &str) -> Vec<u8> {
    let path = format!(
        "{}/../../templates/emails/{rel}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("vendored template readable ({rel}): {e}"))
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn vendored_templates_match_frozen_originals() {
    for (rel, golden) in TEMPLATES {
        let bytes = vendored(rel);
        assert_eq!(
            hex_digest(&bytes),
            golden,
            "{rel} differs from frozen original"
        );
    }
}

#[test]
fn embedded_consts_match_vendored_files() {
    use crate::tasks_mail::mail_send::{
        ANALYTICS_EXPORT_TEMPLATE, EMAIL_UPDATED_TEMPLATE, FORGOT_PASSWORD_TEMPLATE,
        MAGIC_SIGNIN_TEMPLATE,
    };
    use crate::tasks_mail::membership_mail::{
        PROJECT_ADDITION_TEMPLATE, PROJECT_INVITATION_TEMPLATE, USER_ACTIVATION_TEMPLATE,
        USER_DEACTIVATION_TEMPLATE, WORKSPACE_INVITATION_TEMPLATE,
    };
    use crate::tasks_webhooks::webhook_send::DEACTIVATION_HTML_SOURCE;
    let cases: [(&str, &str); 10] = [
        ("auth/magic_signin.html", MAGIC_SIGNIN_TEMPLATE),
        ("auth/forgot_password.html", FORGOT_PASSWORD_TEMPLATE),
        ("user/email_updated.html", EMAIL_UPDATED_TEMPLATE),
        ("exports/analytics.html", ANALYTICS_EXPORT_TEMPLATE),
        ("user/user_activation.html", USER_ACTIVATION_TEMPLATE),
        ("user/user_deactivation.html", USER_DEACTIVATION_TEMPLATE),
        (
            "notifications/project_addition.html",
            PROJECT_ADDITION_TEMPLATE,
        ),
        (
            "invitations/workspace_invitation.html",
            WORKSPACE_INVITATION_TEMPLATE,
        ),
        (
            "invitations/project_invitation.html",
            PROJECT_INVITATION_TEMPLATE,
        ),
        (
            "notifications/webhook-deactivate.html",
            DEACTIVATION_HTML_SOURCE,
        ),
        // `notifications/issue-updates.html` embeds as the private
        // `tasks_mail::live::ISSUE_UPDATES_SOURCE`; its wiring test lives
        // in that module. `test_email.html` is an inline const in
        // pidash-services, pinned by `template_matches_vendored_copy`.
    ];
    for (rel, embedded) in cases {
        let bytes = vendored(rel);
        assert_eq!(
            embedded.as_bytes(),
            bytes.as_slice(),
            "{rel} embed points at the wrong file"
        );
    }
}
