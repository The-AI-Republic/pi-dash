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
pub(crate) const NEW_OPENDASH: &[u8] = b"new opendash binary";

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
/// (`pidash-<target>/pidash` plus `pidash-<target>/engine/<v>/…`): a
/// `pidash-v` archive from before rev 5, with no `opendash`.
pub(crate) fn write_archive(dir: &Path, payload: Payload) -> PathBuf {
    write_line_archive(dir, Line::Pidash, &["pidash"], payload)
}

/// Write `line`'s archive into `dir` (`<line>-<target>/…`), holding the
/// executables `commands` (when `payload.binary`) and the engine.
pub(crate) fn write_line_archive(
    dir: &Path,
    line: Line,
    commands: &[&str],
    payload: Payload,
) -> PathBuf {
    let src = dir.join("src");
    let top_name = format!("{}-{TARGET}", line.command());
    let top = src.join(&top_name);
    fs::create_dir_all(&top).unwrap();
    if payload.binary {
        for command in commands {
            let bytes = if *command == "opendash" {
                NEW_OPENDASH
            } else {
                NEW_PIDASH
            };
            fs::write(top.join(command), bytes).unwrap();
        }
    }
    if payload.agent {
        let engine = top.join("engine").join(AGENT);
        fs::create_dir_all(&engine).unwrap();
        fs::write(engine.join("pidash-agent-engine"), b"new engine").unwrap();
        fs::write(engine.join("LICENSE"), b"license").unwrap();
        fs::write(engine.join("NOTICE"), b"notice").unwrap();
        if payload.agent_helpers {
            for helper in crate::opendash_agent::install::helper_names(false, true) {
                fs::write(engine.join(helper), b"helper").unwrap();
            }
        }
    }
    let archive = dir.join(line.archive_name(TARGET));
    let status = Command::new("tar")
        .arg("-cJf")
        .arg(&archive)
        .arg("-C")
        .arg(&src)
        .arg(&top_name)
        .status()
        .unwrap();
    assert!(status.success());
    fs::remove_dir_all(&src).unwrap();
    archive
}

/// A manifest over every regular file now in `dir` (except the manifest and
/// its bundle), plus an empty bundle.
pub(crate) fn write_manifest(dir: &Path, family: &str, repository: &str, tag: &str) {
    write_line_manifest(dir, Line::Pidash, family, repository, tag)
}

/// [`write_manifest`] under `line`'s manifest and bundle names.
pub(crate) fn write_line_manifest(
    dir: &Path,
    line: Line,
    family: &str,
    repository: &str,
    tag: &str,
) {
    let (manifest_name, bundle_name) = manifest_files(line);
    let mut assets = serde_json::Map::new();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if name == manifest_name || name == bundle_name || !entry.file_type().unwrap().is_file() {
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
        dir.join(manifest_name),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(dir.join(bundle_name), b"{}").unwrap();
}

/// A complete, consistent release for VERSION.
pub(crate) fn good_release(dir: &Path) {
    write_archive(dir, Payload::GOOD);
    write_manifest(dir, FAMILY, repository(), &tag_for(VERSION));
}

async fn stage(dir: &Path, signatures: Signatures) -> Result<StagedRelease> {
    stage_from_dir(dir, VERSION, TARGET, &signatures, Line::Pidash).await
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
        .join(crate::opendash_agent::install::archive_name(TARGET));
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
            .join(crate::opendash_agent::install::archive_name(TARGET));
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
    let name = crate::opendash_agent::install::archive_name(TARGET);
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

#[tokio::test]
async fn a_rev5_pidash_archive_stages_both_commands() {
    let tmp = tempfile::tempdir().unwrap();
    write_line_archive(
        tmp.path(),
        Line::Pidash,
        &["pidash", "opendash"],
        Payload::GOOD,
    );
    write_manifest(tmp.path(), FAMILY, repository(), &tag_for(VERSION));
    let staged = stage(tmp.path(), Signatures::AcceptAll).await.unwrap();
    assert_eq!(staged.line, Line::Pidash);
    let names: Vec<&str> = staged.commands.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["pidash", "opendash"]);
    assert_eq!(fs::read(&staged.binary).unwrap(), NEW_PIDASH);
    assert_eq!(fs::read(&staged.commands[1].1).unwrap(), NEW_OPENDASH);
}

#[tokio::test]
async fn an_opendash_release_stages_opendash_from_its_own_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    write_line_archive(tmp.path(), Line::Opendash, &["opendash"], Payload::GOOD);
    write_line_manifest(
        tmp.path(),
        Line::Opendash,
        FAMILY,
        repository(),
        &Line::Opendash.tag_for(VERSION),
    );
    assert!(tmp.path().join(OPENDASH_MANIFEST_NAME).is_file());
    assert!(!tmp.path().join(MANIFEST_NAME).exists());
    let staged = stage_from_dir(
        tmp.path(),
        VERSION,
        TARGET,
        &Signatures::AcceptAll,
        Line::Opendash,
    )
    .await
    .unwrap();
    assert_eq!(staged.tag, Line::Opendash.tag_for(VERSION));
    assert_eq!(staged.commands.len(), 1);
    assert_eq!(fs::read(&staged.binary).unwrap(), NEW_OPENDASH);
}

#[tokio::test]
async fn an_opendash_release_without_opendash_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    write_line_archive(tmp.path(), Line::Opendash, &[], Payload::GOOD);
    write_line_manifest(
        tmp.path(),
        Line::Opendash,
        FAMILY,
        repository(),
        &Line::Opendash.tag_for(VERSION),
    );
    let result = stage_from_dir(
        tmp.path(),
        VERSION,
        TARGET,
        &Signatures::AcceptAll,
        Line::Opendash,
    )
    .await;
    assert_refused(result, "holds no opendash executable");
}

#[tokio::test]
async fn an_opendash_install_does_not_accept_a_pidash_tag() {
    // A pidash-v manifest renamed to the opendash name must not pass as an
    // opendash release: the signed tag decides.
    let tmp = tempfile::tempdir().unwrap();
    write_line_archive(tmp.path(), Line::Opendash, &["opendash"], Payload::GOOD);
    write_line_manifest(
        tmp.path(),
        Line::Opendash,
        FAMILY,
        repository(),
        &Line::Pidash.tag_for(VERSION),
    );
    let result = stage_from_dir(
        tmp.path(),
        VERSION,
        TARGET,
        &Signatures::AcceptAll,
        Line::Opendash,
    )
    .await;
    assert!(
        result.is_err(),
        "a pidash-v manifest must not stage for an opendash install"
    );
}

#[test]
fn each_line_reads_its_own_manifest_and_tags() {
    assert_eq!(
        sources_for(Line::Pidash, "1.0.0"),
        vec![
            ("opendash-v1.0.0".to_string(), MANIFEST_NAME),
            ("pidash-v1.0.0".to_string(), MANIFEST_NAME),
        ]
    );
    assert_eq!(
        sources_for(Line::Opendash, "1.0.0"),
        vec![("opendash-v1.0.0".to_string(), OPENDASH_MANIFEST_NAME)]
    );
    // Runners 0.1.39–0.1.40 request MANIFEST_NAME at opendash-v first; the
    // opendash line must publish under another name so they get a 404.
    assert_ne!(OPENDASH_MANIFEST_NAME, MANIFEST_NAME);
}
