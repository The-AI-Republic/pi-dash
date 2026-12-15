//! Fail-closed tests for signed runner releases. The fixtures are real
//! `.tar.xz` archives with real digests; only the Sigstore check is a test
//! double (`Signatures::AcceptAll` / `RejectAll`), except where the real
//! verifier is exercised on a bundle that cannot be valid.

use super::*;
use std::fs;
use std::process::Command;

pub(crate) const TARGET: &str = "x86_64-unknown-linux-gnu";
pub(crate) const VERSION: &str = "0.1.31";
pub(crate) const AGENT: &str = "0.153.4";
pub(crate) const NEW_PIDASH: &[u8] = b"new pidash binary";

/// What goes into the fixture archive.
#[derive(Clone, Copy)]
pub(crate) struct Payload {
    pub binary: bool,
    pub agent: bool,
    pub agent_helpers: bool,
}

impl Payload {
    pub(crate) const GOOD: Payload = Payload {
        binary: true,
        agent: true,
        agent_helpers: true,
    };
}

/// Write `pidash-<TARGET>.tar.xz` into `dir`, laid out as cargo-dist does
/// (`pidash-<target>/pidash` plus `pidash-<target>/engine/<v>/…`).
pub(crate) fn write_archive(dir: &Path, payload: Payload) -> PathBuf {
    let src = dir.join("src");
    let top = src.join(format!("pidash-{TARGET}"));
    fs::create_dir_all(&top).unwrap();
    if payload.binary {
        fs::write(top.join("pidash"), NEW_PIDASH).unwrap();
    }
    if payload.agent {
        let engine = top.join("engine").join(AGENT);
        fs::create_dir_all(&engine).unwrap();
        fs::write(engine.join("pidash-agent-engine"), b"new engine").unwrap();
        fs::write(engine.join("LICENSE"), b"license").unwrap();
        fs::write(engine.join("NOTICE"), b"notice").unwrap();
        if payload.agent_helpers {
            for helper in crate::pidash_agent::install::helper_names(false, true) {
                fs::write(engine.join(helper), b"helper").unwrap();
            }
        }
    }
    let archive = dir.join(crate::pidash_agent::install::archive_name(TARGET));
    let status = Command::new("tar")
        .arg("-cJf")
        .arg(&archive)
        .arg("-C")
        .arg(&src)
        .arg(format!("pidash-{TARGET}"))
        .status()
        .unwrap();
    assert!(status.success());
    fs::remove_dir_all(&src).unwrap();
    archive
}

/// A manifest over every regular file now in `dir` (except the manifest and
/// its bundle), plus an empty bundle.
pub(crate) fn write_manifest(dir: &Path, family: &str, repository: &str, tag: &str) {
    let mut assets = serde_json::Map::new();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if name == MANIFEST_NAME || name == BUNDLE_NAME || !entry.file_type().unwrap().is_file() {
            continue;
        }
        let (sha256, size) = digest_file(&entry.path()).unwrap();
        assets.insert(name, serde_json::json!({"sha256": sha256, "size": size}));
    }
    let manifest = serde_json::json!({
        "schema": SCHEMA,
        "family": family,
        "repository": repository,
        "tag": tag,
        "commit": "0123456789abcdef0123456789abcdef01234567",
        "assets": assets,
    });
    fs::write(
        dir.join(MANIFEST_NAME),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(dir.join(BUNDLE_NAME), b"{}").unwrap();
}

/// A complete, consistent release for VERSION.
pub(crate) fn good_release(dir: &Path) {
    write_archive(dir, Payload::GOOD);
    write_manifest(dir, FAMILY, repository(), &tag_for(VERSION));
}

async fn stage(dir: &Path, signatures: Signatures) -> Result<StagedRelease> {
    stage_from_dir(dir, VERSION, TARGET, &signatures).await
}

fn assert_refused(result: Result<StagedRelease>, needle: &str) {
    let err = format!("{:#}", result.expect_err("the release must be refused"));
    assert!(err.contains(needle), "expected {needle:?} in: {err}");
}

#[test]
fn names_and_identity() {
    assert_eq!(repository(), "The-AI-Republic/pi-dash");
    assert_eq!(tag_for("0.1.31"), "opendash-v0.1.31");
    assert_eq!(legacy_tag_for("0.1.31"), "pidash-v0.1.31");
    // Fetch order: the Open Dash tag, then the legacy tag.
    assert_eq!(
        tags_for("0.1.31"),
        ["opendash-v0.1.31".to_string(), "pidash-v0.1.31".to_string()]
    );
    assert_eq!(
        signer_identity("The-AI-Republic/pi-dash"),
        "https://github.com/The-AI-Republic/pi-dash/.github/workflows/release.yml@refs/heads/main"
    );
    assert_eq!(
        asset_url(
            "https://example.test/releases/download/",
            "pidash-v1.2.3",
            MANIFEST_NAME
        ),
        "https://example.test/releases/download/pidash-v1.2.3/release-manifest.json"
    );
}

#[tokio::test]
async fn a_good_release_stages() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    let staged = stage(tmp.path(), Signatures::AcceptAll).await.unwrap();
    assert_eq!(staged.tag, "opendash-v0.1.31");
    assert_eq!(staged.agent_versions, vec![AGENT.to_string()]);
    assert_eq!(fs::read(&staged.binary).unwrap(), NEW_PIDASH);
}

#[tokio::test]
async fn a_good_release_from_the_legacy_tag_stages() {
    // Every release is also published as `pidash-v<version>`, with its own
    // manifest naming that tag; install.sh from that release hands its
    // files to the new pidash, which must accept them.
    let tmp = tempfile::tempdir().unwrap();
    write_archive(tmp.path(), Payload::GOOD);
    write_manifest(tmp.path(), FAMILY, repository(), &legacy_tag_for(VERSION));
    let staged = stage(tmp.path(), Signatures::AcceptAll).await.unwrap();
    assert_eq!(staged.tag, "pidash-v0.1.31");
    assert_eq!(fs::read(&staged.binary).unwrap(), NEW_PIDASH);
}

#[tokio::test]
async fn an_older_legacy_manifest_never_passes_for_a_newer_version() {
    let tmp = tempfile::tempdir().unwrap();
    write_archive(tmp.path(), Payload::GOOD);
    write_manifest(tmp.path(), FAMILY, repository(), &legacy_tag_for("0.1.30"));
    assert_refused(stage(tmp.path(), Signatures::AcceptAll).await, "wrong tag");
}

#[test]
fn parse_manifest_wants_one_of_the_accepted_tags() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    let blob = fs::read(tmp.path().join(MANIFEST_NAME)).unwrap();
    // Exactly the tag it was fetched from.
    assert!(parse_manifest(&blob, &legacy_tag_for(VERSION), repository()).is_err());
    let manifest = parse_manifest_for(&blob, &tags_for(VERSION), repository()).unwrap();
    assert_eq!(manifest.tag, tag_for(VERSION));
    let err = parse_manifest_for(&blob, &tags_for("0.1.30"), repository()).unwrap_err();
    assert!(format!("{err:#}").contains("wrong tag"), "{err:#}");
}

#[tokio::test]
async fn an_unsigned_release_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    assert_refused(
        stage(tmp.path(), Signatures::RejectAll).await,
        "does not verify",
    );
}

#[tokio::test]
async fn a_release_without_its_bundle_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    fs::remove_file(tmp.path().join(BUNDLE_NAME)).unwrap();
    assert_refused(stage(tmp.path(), Signatures::AcceptAll).await, BUNDLE_NAME);
}

#[tokio::test]
async fn a_release_without_its_manifest_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    fs::remove_file(tmp.path().join(MANIFEST_NAME)).unwrap();
    assert_refused(
        stage(tmp.path(), Signatures::AcceptAll).await,
        MANIFEST_NAME,
    );
}

#[tokio::test]
async fn a_platform_manifest_never_passes_for_the_runner() {
    let tmp = tempfile::tempdir().unwrap();
    write_archive(tmp.path(), Payload::GOOD);
    write_manifest(tmp.path(), "platform", repository(), &tag_for(VERSION));
    assert_refused(
        stage(tmp.path(), Signatures::AcceptAll).await,
        "wrong family",
    );
}

#[tokio::test]
async fn an_older_release_manifest_never_passes_for_a_newer_tag() {
    // Mixed: a genuine older manifest served beside the newer archive.
    let tmp = tempfile::tempdir().unwrap();
    write_archive(tmp.path(), Payload::GOOD);
    write_manifest(tmp.path(), FAMILY, repository(), &tag_for("0.1.30"));
    assert_refused(stage(tmp.path(), Signatures::AcceptAll).await, "wrong tag");
}

#[tokio::test]
async fn another_repositorys_manifest_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_archive(tmp.path(), Payload::GOOD);
    write_manifest(tmp.path(), FAMILY, "someone/fork", &tag_for(VERSION));
    assert_refused(
        stage(tmp.path(), Signatures::AcceptAll).await,
        "wrong repository",
    );
}

#[tokio::test]
async fn an_unknown_schema_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    let path = tmp.path().join(MANIFEST_NAME);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    manifest["schema"] = serde_json::json!(2);
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert_refused(stage(tmp.path(), Signatures::AcceptAll).await, "schema");
}

#[tokio::test]
async fn an_archive_that_does_not_match_its_signed_digest_is_refused() {
    // Mixed: the signed manifest is for one archive, the bytes are another.
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    let archive = tmp
        .path()
        .join(crate::pidash_agent::install::archive_name(TARGET));
    let mut bytes = fs::read(&archive).unwrap();
    bytes.push(0);
    fs::write(&archive, bytes).unwrap();
    assert_refused(
        stage(tmp.path(), Signatures::AcceptAll).await,
        "digest mismatch",
    );
}

#[tokio::test]
async fn an_archive_the_manifest_does_not_list_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_manifest(tmp.path(), FAMILY, repository(), &tag_for(VERSION));
    write_archive(tmp.path(), Payload::GOOD);
    assert_refused(stage(tmp.path(), Signatures::AcceptAll).await, "lists no");
}

#[tokio::test]
async fn a_symlinked_archive_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    #[cfg(unix)]
    {
        let archive = tmp
            .path()
            .join(crate::pidash_agent::install::archive_name(TARGET));
        let real = tmp.path().join("real.tar.xz");
        fs::rename(&archive, &real).unwrap();
        std::os::unix::fs::symlink(&real, &archive).unwrap();
        assert_refused(
            stage(tmp.path(), Signatures::AcceptAll).await,
            "not a regular file",
        );
    }
}

#[tokio::test]
async fn a_signed_archive_with_an_incomplete_agent_payload_is_refused() {
    // The runner archive passes its digest check, but the Open Dash Agent
    // payload inside it is missing its sandbox helper.
    let tmp = tempfile::tempdir().unwrap();
    write_archive(
        tmp.path(),
        Payload {
            agent_helpers: false,
            ..Payload::GOOD
        },
    );
    write_manifest(tmp.path(), FAMILY, repository(), &tag_for(VERSION));
    assert_refused(
        stage(tmp.path(), Signatures::AcceptAll).await,
        "Open Dash Agent",
    );
}

#[tokio::test]
async fn a_signed_archive_without_an_agent_payload_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_archive(
        tmp.path(),
        Payload {
            agent: false,
            ..Payload::GOOD
        },
    );
    write_manifest(tmp.path(), FAMILY, repository(), &tag_for(VERSION));
    assert_refused(
        stage(tmp.path(), Signatures::AcceptAll).await,
        "Open Dash Agent",
    );
}

#[tokio::test]
async fn a_signed_archive_without_pidash_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_archive(
        tmp.path(),
        Payload {
            binary: false,
            ..Payload::GOOD
        },
    );
    write_manifest(tmp.path(), FAMILY, repository(), &tag_for(VERSION));
    assert_refused(stage(tmp.path(), Signatures::AcceptAll).await, "no pidash");
}

#[test]
fn check_file_wants_the_signed_digest_and_size() {
    let tmp = tempfile::tempdir().unwrap();
    good_release(tmp.path());
    let blob = fs::read(tmp.path().join(MANIFEST_NAME)).unwrap();
    let manifest = parse_manifest(&blob, &tag_for(VERSION), repository()).unwrap();
    let name = crate::pidash_agent::install::archive_name(TARGET);
    manifest.check_file(&name, &tmp.path().join(&name)).unwrap();
    assert!(
        manifest
            .check_file("nope.tar.xz", &tmp.path().join(&name))
            .is_err()
    );

    let mut wrong_size = manifest.clone();
    wrong_size.assets.get_mut(&name).unwrap().size = Some(1);
    assert!(
        wrong_size
            .check_file(&name, &tmp.path().join(&name))
            .is_err()
    );
}

#[test]
fn parse_manifest_refuses_unsafe_or_malformed_entries() {
    let tag = tag_for(VERSION);
    let base = |assets: serde_json::Value| {
        serde_json::to_vec(&serde_json::json!({
            "schema": 1, "family": "runner", "repository": repository(),
            "tag": tag, "commit": "0123456789abcdef0123456789abcdef01234567",
            "assets": assets,
        }))
        .unwrap()
    };
    let good_sha = "a".repeat(64);
    assert!(
        parse_manifest(
            &base(serde_json::json!({"x.tar.xz": {"sha256": good_sha}})),
            &tag,
            repository()
        )
        .is_ok()
    );
    for bad in [
        serde_json::json!({}),
        serde_json::json!({"../x": {"sha256": good_sha}}),
        serde_json::json!({".hidden": {"sha256": good_sha}}),
        serde_json::json!({"x.tar.xz": {"sha256": "nothex"}}),
        serde_json::json!({"x.tar.xz": {}}),
    ] {
        assert!(
            parse_manifest(&base(bad.clone()), &tag, repository()).is_err(),
            "{bad}"
        );
    }
    assert!(parse_manifest(b"not json", &tag, repository()).is_err());
}

#[tokio::test]
async fn the_real_verifier_refuses_a_bundle_that_is_not_a_signature() {
    // Unsigned fixtures against the production verifier: refused before any
    // network access, because there is no signature to check.
    let identity = signer_identity(repository());
    for bundle in [&b""[..], b"not json", b"{}", b"{\"mediaType\":\"x\"}"] {
        let err = Signatures::Sigstore
            .check(b"manifest", bundle, &identity)
            .await
            .expect_err("an unsigned bundle must not verify");
        assert!(format!("{err:#}").contains("signature"), "{err:#}");
    }
}
