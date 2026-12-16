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
//! by the P5 text-rewrites review. The one later change is the footer's
//! legal entity, "Pi Dash Software, Inc." → "AI Republic, Inc." (design §9).

use sha2::{Digest, Sha256};

/// `(vendored path under rust-api/templates/emails/, frozen sha256)`.
/// Hashes of the files under `rust-api/templates/emails/`. Recorded from
/// `apps/api/templates/emails/` at copy time, re-baselined by the P5 rename
/// and last changed by the footer's legal-entity edit (design §9); the
/// Django copies no longer match.
const TEMPLATES: [(&str, &str); 12] = [
    (
        "auth/magic_signin.html",
        "c1fa4dab1a3105dc026e348788a0f82e3aee6d9a9145706cfc5cad85c849c74a",
    ),
    (
        "auth/forgot_password.html",
        "92f16bc5c3374e73c2e8bd3cc28a8507d337eb104faa712c3e1b09749aeb492e",
    ),
    (
        "user/email_updated.html",
        "9597e4372e191f9d3fb1b37f909376b53b56edcc184cbd61b9ceb1b4b8ff20a9",
    ),
    (
        "exports/analytics.html",
        "dcd197721da8a0ca5bc45c0fb3ede6cf5461f6707d6f8c645a5730d36768eda3",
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
        "7e105747ffa23fcb3833ed51370ca14d93e08d38111b48725ebcab878511a8bd",
    ),
    (
        "invitations/workspace_invitation.html",
        "79c12954cf5467257dc1391dcaabf4dc8446257077689fe15041558b21075a7c",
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
