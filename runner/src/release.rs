//! Signed runner releases.
//!
//! Every runner release is published under two tags at the same commit,
//! `opendash-vX.Y.Z` and the legacy `pidash-vX.Y.Z` (installed runners up to
//! 0.1.38 only know the legacy one), with the same binaries. Each tag's
//! release carries its own `release-manifest.json`, which names that tag, and
//! its Sigstore bundle `release-manifest.json.sigstore.json`, signed keyless
//! by `.github/workflows/release.yml` on `main` (`release/verify/README.md`).
//! The manifest lists the SHA-256 and size of every other asset of that
//! release.
//!
//! Everything `pidash` downloads from a release goes through here, in this
//! order, and stops at the first failure:
//!
//! 1. The bundle verifies for the manifest's exact bytes, with a certificate
//!    for the runner workflow's identity. Nothing in the manifest is read
//!    before that.
//! 2. The manifest is a runner manifest for this repository and for the exact
//!    tag it was downloaded from (for a directory the caller filled, either
//!    tag of the exact version asked for), so a platform manifest, another
//!    fork's, or an older release's never passes.
//! 3. The archive for this build's target matches its signed digest and size.
//! 4. The archive's Open Dash Agent payload (`engine/<version>/`) is complete,
//!    and the archive holds a regular `pidash` executable.
//!
//! [`fetch_and_stage`] does all four into a staging directory and touches
//! nothing else, so a release that fails any step leaves the active install
//! exactly as it was. Callers then install from the staged, verified bytes:
//! the engine directory by `pidash engine install` and the daemon's
//! auto-install, and both the engine and the `pidash` binary by
//! `pidash update` (`crate::cli::update`). Nothing is downloaded twice, and
//! there is no fallback to an unsigned checksum file or a mutable "latest"
//! URL.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::util::self_exe::Line;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

/// The signed manifest's file name in `pidash-v*` releases, and in both tags
/// of releases up to 0.1.40.
pub const MANIFEST_NAME: &str = "release-manifest.json";
/// The Sigstore bundle for [`MANIFEST_NAME`].
pub const BUNDLE_NAME: &str = "release-manifest.json.sigstore.json";
/// The signed manifest's file name in `opendash-v*` releases from rev 5 on
/// (design §5 "P2, rev 5"). A different name on purpose: runners 0.1.39 and
/// 0.1.40 fetch every update from `opendash-v` first and move on to
/// `pidash-v` only when it has no [`MANIFEST_NAME`] (404), so this name
/// sends them to `pidash-v`, whose archive still carries their `pidash`.
pub const OPENDASH_MANIFEST_NAME: &str = "opendash-release-manifest.json";
/// The Sigstore bundle for [`OPENDASH_MANIFEST_NAME`].
pub const OPENDASH_BUNDLE_NAME: &str = "opendash-release-manifest.json.sigstore.json";

/// The manifest and bundle file names a line's releases are read from.
pub fn manifest_files(line: Line) -> (&'static str, &'static str) {
    match line {
        Line::Pidash => (MANIFEST_NAME, BUNDLE_NAME),
        Line::Opendash => (OPENDASH_MANIFEST_NAME, OPENDASH_BUNDLE_NAME),
    }
}

/// Where a line looks for `version`, in order: `(tag, manifest file)`. Only
/// a 404 moves on to the next.
///
/// A `pidash` install keeps the order runners 0.1.39–0.1.40 use, so it reads
/// the same files they do: `opendash-v` (which from rev 5 on has no
/// [`MANIFEST_NAME`]) and then `pidash-v`. An `opendash` install reads only
/// `opendash-v`, under its own manifest name.
pub fn sources_for(line: Line, version: &str) -> Vec<(String, &'static str)> {
    match line {
        Line::Pidash => tags_for(version)
            .into_iter()
            .map(|tag| (tag, MANIFEST_NAME))
            .collect(),
        Line::Opendash => vec![(Line::Opendash.tag_for(version), OPENDASH_MANIFEST_NAME)],
    }
}
/// The only manifest schema this build understands.
pub const SCHEMA: u64 = 1;
/// The release family `pidash` itself ships in.
pub const FAMILY: &str = "runner";
/// The OIDC issuer of GitHub Actions' keyless signing certificates.
pub const OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
/// The workflow that signs runner releases.
pub const SIGNING_WORKFLOW: &str = "release.yml";
/// The publisher only deploys from `main`, so a genuine release is always
/// signed by the workflow at this ref.
pub const SIGNING_REF: &str = "refs/heads/main";

/// `OWNER/REPO` of the repository this build came from (`Cargo.toml`'s
/// `repository`); its releases are the only ones it accepts.
pub fn repository() -> &'static str {
    env!("CARGO_PKG_REPOSITORY")
        .trim_end_matches('/')
        .trim_start_matches("https://github.com/")
}

/// Prefix of the tag new installs download from.
pub const TAG_PREFIX: &str = "opendash-v";
/// Prefix of the legacy tag every release is also published under: the
/// updater of installed runners up to 0.1.38 fetches only this one.
pub const LEGACY_TAG_PREFIX: &str = "pidash-v";

/// The immutable tag of a runner release version (`opendash-v<version>`).
pub fn tag_for(version: &str) -> String {
    format!("{TAG_PREFIX}{version}")
}

/// The legacy tag the same release is also published under
/// (`pidash-v<version>`).
pub fn legacy_tag_for(version: &str) -> String {
    format!("{LEGACY_TAG_PREFIX}{version}")
}

/// Both tags of `version`, in the order they are fetched: the Open Dash tag
/// first, then the legacy tag when the first has no release (404).
pub fn tags_for(version: &str) -> [String; 2] {
    [tag_for(version), legacy_tag_for(version)]
}

/// The certificate identity a genuine runner release of `repository` is
/// signed with.
pub fn signer_identity(repository: &str) -> String {
    format!("https://github.com/{repository}/.github/workflows/{SIGNING_WORKFLOW}@{SIGNING_REF}")
}

/// How the manifest's signature is checked.
#[derive(Debug, Clone, Copy)]
pub enum Signatures {
    /// Sigstore's public-good trust root (production).
    Sigstore,
    /// Test double: every bundle verifies.
    #[cfg(test)]
    AcceptAll,
    /// Test double: no bundle verifies.
    #[cfg(test)]
    RejectAll,
}

impl Signatures {
    /// `Ok(())` only when `bundle` is a valid signature over exactly `blob`
    /// by `identity`.
    pub async fn check(&self, blob: &[u8], bundle: &[u8], identity: &str) -> Result<()> {
        match self {
            Signatures::Sigstore => sigstore_check(blob, bundle, identity).await,
            #[cfg(test)]
            Signatures::AcceptAll => Ok(()),
            #[cfg(test)]
            Signatures::RejectAll => bail!("signature does not verify for {identity} (test)"),
        }
    }
}

async fn sigstore_check(blob: &[u8], bundle: &[u8], identity: &str) -> Result<()> {
    use sigstore::bundle::Bundle;
    use sigstore::bundle::verify::{Verifier, policy::Identity};

    let bundle: Bundle = serde_json::from_slice(bundle)
        .map_err(|e| anyhow::anyhow!("signature bundle is not a Sigstore bundle: {e}"))?;
    // An empty or partial bundle carries no signature to check; refuse it
    // here rather than hand it to the verifier.
    if bundle.verification_material.is_none() || bundle.content.is_none() {
        bail!("signature bundle holds no signature");
    }
    let verifier = Verifier::production().await.map_err(|e| {
        anyhow::anyhow!("loading Sigstore's trust root to check the signature: {e}")
    })?;
    let policy = Identity::new(identity, OIDC_ISSUER);
    // `offline`: the bundle carries its own transparency-log entry and proof,
    // checked against the trust root; no Rekor lookup.
    verifier
        .verify(blob, bundle, &policy, true)
        .await
        .map_err(|e| anyhow::anyhow!("signature does not verify for {identity}: {e}"))
}

/// One asset's signed digest.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    pub sha256: String,
    #[serde(default)]
    pub size: Option<u64>,
}

/// A runner manifest whose signature, family, repository and tag checked out.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub tag: String,
    pub commit: String,
    pub assets: BTreeMap<String, Asset>,
}

/// Check the signature over `blob`, then its fields; its tag must be one of
/// `accepted`. Nothing in `blob` is parsed until the signature passed.
pub async fn verify_manifest(
    blob: &[u8],
    bundle: &[u8],
    accepted: &[String],
    repository: &str,
    signatures: &Signatures,
) -> Result<Manifest> {
    signatures
        .check(blob, bundle, &signer_identity(repository))
        .await?;
    parse_manifest_for(blob, accepted, repository)
}

/// The manifest's own fields, after its signature passed; its tag must be
/// exactly `tag`.
pub fn parse_manifest(blob: &[u8], tag: &str, repository: &str) -> Result<Manifest> {
    parse_manifest_for(blob, &[tag.to_string()], repository)
}

/// The manifest's own fields, after its signature passed; its tag must be
/// one of `accepted`.
pub fn parse_manifest_for(blob: &[u8], accepted: &[String], repository: &str) -> Result<Manifest> {
    #[derive(Deserialize)]
    struct Raw {
        schema: Option<u64>,
        family: Option<String>,
        repository: Option<String>,
        tag: Option<String>,
        commit: Option<String>,
        assets: Option<BTreeMap<String, serde_json::Value>>,
        images: Option<serde_json::Value>,
    }
    let raw: Raw =
        serde_json::from_slice(blob).context("the signed manifest is not a JSON object")?;
    if raw.schema != Some(SCHEMA) {
        bail!(
            "unsupported manifest schema {:?} (expected {SCHEMA})",
            raw.schema
        );
    }
    if raw.family.as_deref() != Some(FAMILY) {
        bail!(
            "wrong family: the manifest is for {:?}, expected {FAMILY:?}",
            raw.family
        );
    }
    if raw.repository.as_deref() != Some(repository) {
        bail!(
            "wrong repository: the manifest is for {:?}, expected {repository:?}",
            raw.repository
        );
    }
    let tag = match raw.tag {
        Some(tag) if accepted.contains(&tag) => tag,
        other => bail!(
            "wrong tag: the manifest is for {other:?}, expected {}",
            accepted
                .iter()
                .map(|t| format!("{t:?}"))
                .collect::<Vec<_>>()
                .join(" or ")
        ),
    };
    if raw.images.is_some() {
        bail!("a runner manifest lists no images");
    }
    let commit = raw.commit.unwrap_or_default();
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        bail!("the manifest's commit is not a full SHA");
    }
    let raw_assets = raw.assets.unwrap_or_default();
    if raw_assets.is_empty() {
        bail!("the manifest lists no assets");
    }
    let mut assets = BTreeMap::new();
    for (name, entry) in raw_assets {
        if !safe_name(&name)
            || [
                MANIFEST_NAME,
                BUNDLE_NAME,
                OPENDASH_MANIFEST_NAME,
                OPENDASH_BUNDLE_NAME,
            ]
            .contains(&name.as_str())
        {
            bail!("unsafe asset name in the manifest: {name:?}");
        }
        let asset: Asset = serde_json::from_value(entry)
            .map_err(|_| anyhow::anyhow!("no valid sha256 for {name}"))?;
        if asset.sha256.len() != 64
            || !asset
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            bail!("no valid sha256 for {name}");
        }
        assets.insert(name, asset);
    }
    Ok(Manifest {
        tag,
        commit,
        assets,
    })
}

/// A plain file name: no directory part, no leading dot (the rule
/// `release/verify/release_manifest.py` builds with).
fn safe_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let ok = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'@' | b'-');
    match bytes.next() {
        Some(first) if ok(first) => bytes.all(|b| ok(b) || b == b'.'),
        _ => false,
    }
}

impl Manifest {
    /// `Ok(())` when `path` is a regular file with `name`'s signed digest
    /// and size.
    pub fn check_file(&self, name: &str, path: &Path) -> Result<()> {
        let Some(asset) = self.assets.get(name) else {
            bail!("{} lists no {name}", self.tag);
        };
        let (sha256, size) = digest_file(path)?;
        if sha256 != asset.sha256 || asset.size.is_some_and(|s| s != size) {
            bail!(
                "digest mismatch: {name} is not the file {} signed",
                self.tag
            );
        }
        Ok(())
    }
}

/// A verified release for one target, unpacked in a staging directory.
#[derive(Debug)]
pub struct StagedRelease {
    pub version: String,
    pub tag: String,
    /// Where the archive was unpacked; holds `engine/` (see
    /// `crate::opendash_agent::install::install_from_extracted`).
    pub extracted: PathBuf,
    /// The line it was fetched for.
    pub line: Line,
    /// The archive's executable of the line's command (`pidash` or
    /// `opendash`): the one an update puts at the running binary's path.
    pub binary: PathBuf,
    /// Every command the archive carries for the line, as `(file name,
    /// path)`, `binary` first. A `pidash-v` archive from rev 5 on carries
    /// `pidash` and `opendash`; older ones only `pidash`.
    pub commands: Vec<(String, PathBuf)>,
    /// The Open Dash Agent versions the archive carries, all complete.
    pub agent_versions: Vec<String>,
}

/// Download `version`'s signed manifest, verify it, then download this
/// target's archive, check it against the manifest and unpack it into
/// `staging`. `staging` should be inside the engine root, so the engine can
/// be moved into place with a rename. Nothing outside `staging` is touched.
///
/// The release is fetched from the first of [`sources_for`] `line` that has
/// a manifest; everything, the manifest's tag included, then comes from
/// that one tag.
pub async fn fetch_and_stage(
    base: &str,
    version: &str,
    target: &str,
    staging: &Path,
    signatures: &Signatures,
    line: Line,
) -> Result<StagedRelease> {
    let client = http_client()?;
    let tag = fetch_manifest(&client, base, version, staging, line).await?;
    let (_, bundle_name) = manifest_files(line);
    download(
        &client,
        &asset_url(base, &tag, bundle_name),
        &staging.join(bundle_name),
    )
    .await?;
    let accepted = [tag.clone()];
    // Check the signature before downloading the ~95 MB archive.
    let manifest = read_verified_manifest(staging, &accepted, signatures, line).await?;
    let archive = line.archive_name(target);
    if !manifest.assets.contains_key(&archive) {
        bail!("{tag}'s signed manifest lists no {archive}; refusing to install");
    }
    download(
        &client,
        &asset_url(base, &tag, &archive),
        &staging.join(&archive),
    )
    .await?;
    stage_verified(staging, version, target, &accepted, signatures, line).await
}

/// Download `version`'s manifest into `staging` from the first of
/// [`sources_for`] `line` that has one; returns that tag. Only a 404 moves
/// on to the next tag: any other failure stops here.
async fn fetch_manifest(
    client: &reqwest::Client,
    base: &str,
    version: &str,
    staging: &Path,
    line: Line,
) -> Result<String> {
    let sources = sources_for(line, version);
    for (tag, name) in &sources {
        let url = asset_url(base, tag, name);
        match try_download(client, &url, &staging.join(name)).await? {
            Fetched::Done => return Ok(tag.clone()),
            Fetched::NotFound => {
                tracing::debug!(%url, "no runner release at this tag; trying the next one")
            }
        }
    }
    let (manifest_name, _) = manifest_files(line);
    let tags: Vec<&str> = sources.iter().map(|(tag, _)| tag.as_str()).collect();
    bail!(
        "no {manifest_name} for version {version} at {} (404 Not Found)",
        tags.join(" or ")
    )
}

/// Steps 1 to 4 on a directory that already holds the manifest, its bundle
/// and the archive (what [`fetch_and_stage`] downloads). The manifest may
/// name any tag [`sources_for`] `line` reads, since the caller does not say
/// which release the files came from.
pub async fn stage_from_dir(
    dir: &Path,
    version: &str,
    target: &str,
    signatures: &Signatures,
    line: Line,
) -> Result<StagedRelease> {
    let accepted: Vec<String> = sources_for(line, version)
        .into_iter()
        .map(|(tag, _)| tag)
        .collect();
    stage_verified(dir, version, target, &accepted, signatures, line).await
}

async fn stage_verified(
    dir: &Path,
    version: &str,
    target: &str,
    accepted: &[String],
    signatures: &Signatures,
    line: Line,
) -> Result<StagedRelease> {
    let manifest = read_verified_manifest(dir, accepted, signatures, line).await?;
    let tag = manifest.tag.clone();
    let archive_name = line.archive_name(target);
    if !manifest.assets.contains_key(&archive_name) {
        bail!("{tag}'s signed manifest lists no {archive_name}; refusing to install");
    }
    let archive = dir.join(&archive_name);
    {
        let manifest = manifest.clone();
        let archive = archive.clone();
        let name = archive_name.clone();
        tokio::task::spawn_blocking(move || manifest.check_file(&name, &archive))
            .await
            .context("checking the archive panicked")??;
    }

    let extracted = dir.join("x");
    if extracted.exists() {
        tokio::fs::remove_dir_all(&extracted).await?;
    }
    tokio::fs::create_dir_all(&extracted).await?;
    crate::opendash_agent::install::extract(&archive, &extracted).await?;

    let windows = target.contains("windows");
    let linux = target.contains("linux");
    let agent_versions =
        crate::opendash_agent::install::payload_versions(&extracted, windows, linux)
            .with_context(|| {
                format!("{tag}'s Open Dash Agent payload is not usable; nothing was installed")
            })?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
    let mut commands = Vec::new();
    for (index, name) in line_bin_names(line, windows).iter().enumerate() {
        match find_command(&extracted, name)
            .with_context(|| format!("{archive_name} from {tag}"))?
        {
            Some(path) => commands.push((name.to_string(), path)),
            // The line's own command must be there; `opendash` in a
            // `pidash-v` archive is new in rev 5, so older ones lack it.
            None if index == 0 => bail!(
                "{archive_name} from {tag} holds no {name} executable; refusing to install it"
            ),
            None => {}
        }
    }
    let binary = commands[0].1.clone();
    Ok(StagedRelease {
        version: version.to_string(),
        tag,
        extracted,
        line,
        binary,
        commands,
        agent_versions,
    })
}

/// File names of `line`'s commands for the archive's platform (which may
/// differ from this build's in tests): the line's own command first.
fn line_bin_names(line: Line, windows: bool) -> Vec<String> {
    let names: &[&str] = match line {
        Line::Pidash => &["pidash", "opendash"],
        Line::Opendash => &["opendash"],
    };
    names
        .iter()
        .map(|n| {
            if windows {
                format!("{n}.exe")
            } else {
                n.to_string()
            }
        })
        .collect()
}

/// The archive's executable `name`: at the top (the Windows zip) or in its
/// one top-level directory (the tarballs). Must be a regular file; `None`
/// when there is none.
fn find_command(extracted: &Path, name: &str) -> Result<Option<PathBuf>> {
    let mut candidates = vec![extracted.join(name)];
    for entry in std::fs::read_dir(extracted)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            candidates.push(entry.path().join(name));
        }
    }
    let found: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|p| {
            std::fs::symlink_metadata(p)
                .map(|m| m.file_type().is_file())
                .unwrap_or(false)
        })
        .collect();
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.into_iter().next()),
        _ => bail!("the archive holds more than one {name} executable; refusing to install it"),
    }
}

async fn read_verified_manifest(
    dir: &Path,
    accepted: &[String],
    signatures: &Signatures,
    line: Line,
) -> Result<Manifest> {
    let (manifest_name, bundle_name) = manifest_files(line);
    let blob = read_release_file(dir, manifest_name).await?;
    let bundle = read_release_file(dir, bundle_name).await?;
    verify_manifest(&blob, &bundle, accepted, repository(), signatures)
        .await
        .with_context(|| {
            format!(
                "{} does not verify; nothing was installed",
                accepted.join(" / ")
            )
        })
}

async fn read_release_file(dir: &Path, name: &str) -> Result<Vec<u8>> {
    tokio::fs::read(dir.join(name))
        .await
        .with_context(|| format!("missing {name}; it must come from the same release"))
}

/// `<base>/<tag>/<name>`.
pub fn asset_url(base: &str, tag: &str, name: &str) -> String {
    format!("{}/{tag}/{name}", base.trim_end_matches('/'))
}

pub(crate) fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("pidash/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        // The archive is ~95 MB; bound a stalled transfer, not a slow one.
        .read_timeout(Duration::from_secs(120))
        .build()
        .context("building HTTP client")
}

/// Whether [`try_download`] wrote the file or the server had none.
enum Fetched {
    Done,
    NotFound,
}

async fn download(client: &reqwest::Client, url: &str, dest: &Path) -> Result<()> {
    match try_download(client, url, dest).await? {
        Fetched::Done => Ok(()),
        Fetched::NotFound => bail!("downloading {url}: 404 Not Found"),
    }
}

/// Download `url` into `dest`; [`Fetched::NotFound`] (and nothing written)
/// on a 404, an error on any other failure.
async fn try_download(client: &reqwest::Client, url: &str, dest: &Path) -> Result<Fetched> {
    let response = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("downloading {url}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(Fetched::NotFound);
    }
    let mut response = response
        .error_for_status()
        .with_context(|| format!("downloading {url}"))?;
    let mut file = tokio::fs::File::create(dest)
        .await
        .with_context(|| format!("creating {}", dest.display()))?;
    while let Some(chunk) = response
        .chunk()
        .await
        .with_context(|| format!("downloading {url}"))?
    {
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(Fetched::Done)
}

/// SHA-256 and size of a regular file, refusing anything else (a symlink
/// included).
fn digest_file(path: &Path) -> Result<(String, u64)> {
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("missing {}", path.display()))?;
    if !meta.file_type().is_file() {
        bail!("{} is not a regular file", path.display());
    }
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let size = std::io::copy(&mut file, &mut hasher)?;
    Ok((format!("{:x}", hasher.finalize()), size))
}

#[cfg(test)]
pub(crate) mod tests;
