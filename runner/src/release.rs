//! Signed runner releases.
//!
//! Every runner release (tag `pidash-vX.Y.Z`) carries `release-manifest.json`
//! and its Sigstore bundle `release-manifest.json.sigstore.json`, signed
//! keyless by `.github/workflows/release.yml` on `main`
//! (`release/verify/README.md`). The manifest lists the SHA-256 and size of
//! every other asset of that release.
//!
//! Everything `pidash` downloads from a release goes through here, in this
//! order, and stops at the first failure:
//!
//! 1. The bundle verifies for the manifest's exact bytes, with a certificate
//!    for the runner workflow's identity. Nothing in the manifest is read
//!    before that.
//! 2. The manifest is a runner manifest for this repository and for the exact
//!    tag that was asked for, so a platform manifest, another fork's, or an
//!    older release's never passes.
//! 3. The archive for this build's target matches its signed digest and size.
//! 4. The archive's Pi Dash Agent payload (`engine/<version>/`) is complete,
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
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

/// The signed manifest's file name in every release.
pub const MANIFEST_NAME: &str = "release-manifest.json";
/// The Sigstore bundle for [`MANIFEST_NAME`].
pub const BUNDLE_NAME: &str = "release-manifest.json.sigstore.json";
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

/// The immutable tag of a runner release version.
pub fn tag_for(version: &str) -> String {
    format!("pidash-v{version}")
}

/// The certificate identity a genuine runner release of `repository` is
/// signed with.
pub fn signer_identity(repository: &str) -> String {
    format!(
        "https://github.com/{repository}/.github/workflows/{SIGNING_WORKFLOW}@{SIGNING_REF}"
    )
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
        let _ = (blob, bundle, identity);
        bail!("not implemented")
    }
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

/// Check the signature over `blob`, then its fields. Nothing in `blob` is
/// parsed until the signature passed.
pub async fn verify_manifest(
    blob: &[u8],
    bundle: &[u8],
    tag: &str,
    repository: &str,
    signatures: &Signatures,
) -> Result<Manifest> {
    let _ = (blob, bundle, tag, repository, signatures);
    bail!("not implemented")
}

/// The manifest's own fields, after its signature passed.
pub fn parse_manifest(blob: &[u8], tag: &str, repository: &str) -> Result<Manifest> {
    let _ = (blob, tag, repository);
    bail!("not implemented")
}

impl Manifest {
    /// `Ok(())` when `path` is a regular file with `name`'s signed digest
    /// and size.
    pub fn check_file(&self, name: &str, path: &Path) -> Result<()> {
        let _ = (name, path);
        bail!("not implemented")
    }
}

/// A verified release for one target, unpacked in a staging directory.
#[derive(Debug)]
pub struct StagedRelease {
    pub version: String,
    pub tag: String,
    /// Where the archive was unpacked; holds `engine/` (see
    /// `crate::pidash_agent::install::install_from_extracted`).
    pub extracted: PathBuf,
    /// The archive's `pidash` executable.
    pub binary: PathBuf,
    /// The Pi Dash Agent versions the archive carries, all complete.
    pub agent_versions: Vec<String>,
}

/// Download `version`'s signed manifest, verify it, then download this
/// target's archive, check it against the manifest and unpack it into
/// `staging`. `staging` should be inside the engine root, so the engine can
/// be moved into place with a rename. Nothing outside `staging` is touched.
pub async fn fetch_and_stage(
    base: &str,
    version: &str,
    target: &str,
    staging: &Path,
    signatures: &Signatures,
) -> Result<StagedRelease> {
    let tag = tag_for(version);
    let client = http_client()?;
    for name in [MANIFEST_NAME, BUNDLE_NAME] {
        download(&client, &asset_url(base, &tag, name), &staging.join(name)).await?;
    }
    // Check the signature before downloading the ~95 MB archive.
    let manifest = read_verified_manifest(staging, &tag, signatures).await?;
    let archive = crate::pidash_agent::install::archive_name(target);
    if !manifest.assets.contains_key(&archive) {
        bail!("{tag}'s signed manifest lists no {archive}; refusing to install");
    }
    download(&client, &asset_url(base, &tag, &archive), &staging.join(&archive)).await?;
    stage_from_dir(staging, version, target, signatures).await
}

/// Steps 1 to 4 on a directory that already holds the manifest, its bundle
/// and the archive (what [`fetch_and_stage`] downloads).
pub async fn stage_from_dir(
    dir: &Path,
    version: &str,
    target: &str,
    signatures: &Signatures,
) -> Result<StagedRelease> {
    let _ = (dir, version, target, signatures);
    bail!("not implemented")
}

async fn read_verified_manifest(
    dir: &Path,
    tag: &str,
    signatures: &Signatures,
) -> Result<Manifest> {
    let blob = read_release_file(dir, MANIFEST_NAME).await?;
    let bundle = read_release_file(dir, BUNDLE_NAME).await?;
    verify_manifest(&blob, &bundle, tag, repository(), signatures)
        .await
        .with_context(|| format!("{tag} does not verify; nothing was installed"))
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

async fn download(client: &reqwest::Client, url: &str, dest: &Path) -> Result<()> {
    let mut response = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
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
    Ok(())
}

/// SHA-256 and size of a regular file, refusing anything else (a symlink
/// included).
fn digest_file(path: &Path) -> Result<(String, u64)> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("missing {}", path.display()))?;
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
