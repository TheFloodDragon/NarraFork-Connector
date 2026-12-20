//! The product index is intentional: the repository also publishes executors and
//! remote peers, and its generic GitHub latest release/channel flags can differ.
use super::{InstalledRelease, MAX_BINARY_BYTES, MINIMUM_VERSION, http};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{cmp::Ordering, collections::HashSet};

const GITHUB_INDEX: &str =
    "https://raw.githubusercontent.com/NarraFork/NarraFork/narrafork-updates/update-index-v1.json";
const OFFICIAL_MIRROR: &str =
    "https://narrafork-update.b.domexie.cn/api/v3/products/narrafork/mirror";
const MAX_INDEX_BYTES: usize = 256 * 1024;
const MAX_SIDECAR_BYTES: usize = 64 * 1024;

pub(super) struct Selection {
    pub details: InstalledRelease,
    pub url: String,
    pub origin: http::Origin,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    schema_version: u32,
    repository: String,
    generation: u64,
    channels: Channels,
    releases: Vec<Release>,
}
#[derive(Deserialize)]
struct Channels {
    stable: Option<String>,
    beta: Option<String>,
}
#[derive(Deserialize)]
struct Release {
    version: String,
    tag: String,
    commit: String,
    prerelease: bool,
    files: Vec<Binary>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    sha256: String,
}
#[derive(Deserialize)]
struct Binary {
    name: String,
    size: u64,
    sha256: String,
    sha512: String,
    platform: String,
    metadata: Asset,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Availability {
    schema_version: u32,
    repository: String,
    version: String,
    platform: String,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Sidecar {
    name: String,
    version: String,
    platform: String,
    size: u64,
    sha256: String,
    sha512: String,
    commit: String,
}

pub(super) fn resolve(
    client: &http::Client<'_>,
    source: &str,
    platform: &str,
) -> Result<Selection, &'static str> {
    let (url, origin) = if source == "github" {
        (GITHUB_INDEX.to_owned(), http::Origin::GithubIndex)
    } else {
        (format!("{OFFICIAL_MIRROR}/index"), http::Origin::Official)
    };
    let bytes = client.bytes(&url, origin, MAX_INDEX_BYTES)?;
    let index: Index = serde_json::from_slice(&bytes).map_err(|_| "bootstrapInvalidMetadata")?;
    validate_index(&index)?;
    let mut candidates: Vec<_> = index
        .releases
        .iter()
        .filter(|release| {
            version_cmp(&release.version, MINIMUM_VERSION).is_some_and(|order| !order.is_lt())
        })
        .filter_map(|release| {
            release
                .files
                .iter()
                .find(|file| file.platform == platform)
                .map(|file| (release, file))
        })
        .collect();
    candidates.sort_by(|(left, _), (right, _)| {
        left.prerelease
            .cmp(&right.prerelease)
            .then_with(|| version_cmp(&right.version, &left.version).unwrap_or(Ordering::Equal))
    });
    let (release, binary) = candidates.first().ok_or("bootstrapNoCompatibleRelease")?;
    let details = InstalledRelease {
        schema_version: 1,
        version: release.version.clone(),
        platform: binary.platform.clone(),
        filename: binary.name.clone(),
        size: binary.size,
        sha256: binary.sha256.clone(),
        sha512: binary.sha512.clone(),
        source: source.to_owned(),
        prerelease: release.prerelease,
    };
    validate_details(&details)?;

    let (binary_url, sidecar_url, origin) = if source == "github" {
        let base = format!(
            "https://github.com/NarraFork/NarraFork/releases/download/v{}",
            release.version
        );
        (
            format!("{base}/{}", binary.name),
            format!("{base}/{}", binary.metadata.name),
            http::Origin::GithubAsset,
        )
    } else {
        // A canonical index alone is not a promise of full-binary availability.
        // Older official snapshots intentionally contain only sidecars/patches.
        let bytes = client.bytes(
            &format!(
                "{OFFICIAL_MIRROR}/availability/{}/{}",
                release.version, platform
            ),
            http::Origin::Official,
            MAX_INDEX_BYTES,
        )?;
        let availability: Availability =
            serde_json::from_slice(&bytes).map_err(|_| "bootstrapInvalidMetadata")?;
        if availability.schema_version != 1
            || !availability
                .repository
                .eq_ignore_ascii_case("NarraFork/NarraFork")
            || availability.version != release.version
            || availability.platform != platform
            || availability.assets.len() > 145
        {
            return Err("bootstrapInvalidMetadata");
        }
        for expected in [
            (&binary.name, binary.size, &binary.sha256),
            (
                &binary.metadata.name,
                binary.metadata.size,
                &binary.metadata.sha256,
            ),
        ] {
            let found: Vec<_> = availability
                .assets
                .iter()
                .filter(|asset| asset.name == *expected.0)
                .collect();
            if found.is_empty() {
                return Err("bootstrapSourceUnavailable");
            }
            if found.len() != 1 || found[0].size != expected.1 || found[0].sha256 != *expected.2 {
                return Err("bootstrapInvalidMetadata");
            }
        }
        (
            format!("{OFFICIAL_MIRROR}/assets/{}", binary.sha256),
            format!("{OFFICIAL_MIRROR}/assets/{}", binary.metadata.sha256),
            http::Origin::Official,
        )
    };

    let raw = client.bytes(&sidecar_url, origin, MAX_SIDECAR_BYTES)?;
    if raw.len() as u64 != binary.metadata.size
        || Sha256::digest(&raw).as_slice()
            != decode_hex(&binary.metadata.sha256)
                .ok_or("bootstrapInvalidMetadata")?
                .as_slice()
    {
        return Err("bootstrapChecksumMismatch");
    }
    let sidecar: Sidecar = serde_json::from_slice(&raw).map_err(|_| "bootstrapInvalidMetadata")?;
    if sidecar.name != binary.name
        || sidecar.version != release.version
        || sidecar.platform != platform
        || sidecar.size != binary.size
        || sidecar.sha256 != binary.sha256
        || sidecar.sha512 != binary.sha512
        || !(7..=40).contains(&sidecar.commit.len())
        || !sidecar.commit.bytes().all(lower_hex)
        || !release.commit.starts_with(&sidecar.commit)
    {
        return Err("bootstrapInvalidMetadata");
    }
    Ok(Selection {
        details,
        url: binary_url,
        origin,
    })
}

fn validate_index(index: &Index) -> Result<(), &'static str> {
    if index.schema_version != 1
        || !index.repository.eq_ignore_ascii_case("NarraFork/NarraFork")
        || index.generation == 0
        || index.releases.is_empty()
        || index.releases.len() > 32
    {
        return Err("bootstrapInvalidMetadata");
    }
    let mut seen = HashSet::new();
    for release in &index.releases {
        let version = Version::parse(&release.version).ok_or("bootstrapInvalidMetadata")?;
        if !seen.insert(&release.version)
            || release.tag != format!("v{}", release.version)
            || release.commit.len() != 40
            || !release.commit.bytes().all(lower_hex)
            || (!release.prerelease && !version.prerelease.is_empty())
            || release.files.is_empty()
            || release.files.len() > 8
        {
            return Err("bootstrapInvalidMetadata");
        }
        let mut platforms = HashSet::new();
        for binary in &release.files {
            let suffix = suffix(&binary.platform).ok_or("bootstrapInvalidMetadata")?;
            if !platforms.insert(&binary.platform)
                || binary.name != format!("narrafork-{}-{suffix}", release.version)
                || binary.size == 0
                || binary.size > MAX_BINARY_BYTES
                || decode_hex(&binary.sha256).is_none()
                || decode_sha512(&binary.sha512).is_none()
                || binary.metadata.name != format!("{}.metadata.json", binary.name)
                || binary.metadata.size == 0
                || binary.metadata.size > MAX_SIDECAR_BYTES as u64
                || decode_hex(&binary.metadata.sha256).is_none()
            {
                return Err("bootstrapInvalidMetadata");
            }
        }
    }
    let highest = |stable: bool| {
        index
            .releases
            .iter()
            .filter(|release| !stable || !release.prerelease)
            .max_by(|left, right| {
                version_cmp(&left.version, &right.version)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| left.version.cmp(&right.version))
            })
            .map(|release| release.version.as_str())
    };
    if index.channels.stable.as_deref() != highest(true)
        || index.channels.beta.as_deref() != highest(false)
    {
        return Err("bootstrapInvalidMetadata");
    }
    Ok(())
}

pub(super) fn validate_details(details: &InstalledRelease) -> Result<(), &'static str> {
    let version = Version::parse(&details.version).ok_or("bootstrapInvalidMetadata")?;
    let suffix = match details.platform.as_str() {
        "win-x64-baseline" => "windows-x64-baseline.exe",
        "win-arm64" => "windows-arm64.exe",
        _ => return Err("bootstrapInvalidMetadata"),
    };
    if details.schema_version != 1
        || !matches!(details.source.as_str(), "github" | "official")
        || details.filename != format!("narrafork-{}-{suffix}", details.version)
        || details.size == 0
        || details.size > MAX_BINARY_BYTES
        || decode_hex(&details.sha256).is_none()
        || decode_sha512(&details.sha512).is_none()
        || (!details.prerelease && !version.prerelease.is_empty())
    {
        return Err("bootstrapInvalidMetadata");
    }
    Ok(())
}

fn suffix(platform: &str) -> Option<&'static str> {
    match platform {
        "linux-x64" => Some("linux-x64"),
        "linux-x64-baseline" => Some("linux-x64-baseline"),
        "linux-arm64" => Some("linux-arm64"),
        "darwin-x64" => Some("macos-x64"),
        "darwin-arm64" => Some("macos-arm64"),
        "win-x64" => Some("windows-x64.exe"),
        "win-x64-baseline" => Some("windows-x64-baseline.exe"),
        "win-arm64" => Some("windows-arm64.exe"),
        _ => None,
    }
}
fn lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}
pub(super) fn decode_hex(raw: &str) -> Option<[u8; 32]> {
    if raw.len() != 64 || !raw.bytes().all(lower_hex) {
        return None;
    }
    let mut output = [0u8; 32];
    for (index, bytes) in raw.as_bytes().chunks_exact(2).enumerate() {
        let nibble = |byte: u8| {
            if byte.is_ascii_digit() {
                byte - b'0'
            } else {
                byte - b'a' + 10
            }
        };
        output[index] = (nibble(bytes[0]) << 4) | nibble(bytes[1]);
    }
    Some(output)
}
pub(super) fn decode_sha512(raw: &str) -> Option<[u8; 64]> {
    if raw.len() != 88 || !raw.ends_with("==") {
        return None;
    }
    let mut output = [0u8; 64];
    let (mut accumulated, mut bits, mut written) = (0u16, 0u8, 0usize);
    for byte in raw.bytes().take(86) {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        accumulated = (accumulated << 6) | value as u16;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if written >= output.len() {
                return None;
            }
            output[written] = (accumulated >> bits) as u8;
            written += 1;
        }
        accumulated &= (1 << bits) - 1;
    }
    (written == 64 && bits == 4 && accumulated == 0).then_some(output)
}

// SemVer ordering without another manifest dependency. Version/build identifiers
// are ASCII and bounded before they can enter a local path or a public URL.
#[derive(Eq, PartialEq)]
struct Version {
    core: [u64; 3],
    prerelease: Vec<String>,
}
impl Version {
    fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.len() > 96 || !raw.is_ascii() {
            return None;
        }
        let (raw, build) = raw
            .split_once('+')
            .map_or((raw, None), |(core, build)| (core, Some(build)));
        let identifiers = |text: &str| {
            text.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        };
        if build.is_some_and(|text| !identifiers(text)) {
            return None;
        }
        let (core, pre) = raw
            .split_once('-')
            .map_or((raw, None), |(core, pre)| (core, Some(pre)));
        let mut numbers = core.split('.');
        let mut parsed = [0u64; 3];
        for number in &mut parsed {
            let part = numbers.next()?;
            if part.is_empty()
                || !part.bytes().all(|byte| byte.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return None;
            }
            *number = part.parse().ok()?;
        }
        if numbers.next().is_some() || pre.is_some_and(|text| !identifiers(text)) {
            return None;
        }
        let prerelease: Vec<String> = pre.map_or_else(Vec::new, |text| {
            text.split('.').map(str::to_owned).collect()
        });
        if prerelease.iter().any(|part| {
            part.len() > 1
                && part.starts_with('0')
                && part.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            return None;
        }
        Some(Self {
            core: parsed,
            prerelease,
        })
    }
}
impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    _ => Ordering::Equal,
                },
            )
            .then_with(|| {
                for (left, right) in self.prerelease.iter().zip(&other.prerelease) {
                    let numeric = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
                    let order = match (numeric(left), numeric(right)) {
                        (true, true) => left.len().cmp(&right.len()).then_with(|| left.cmp(right)),
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        (false, false) => left.cmp(right),
                    };
                    if order != Ordering::Equal {
                        return order;
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            })
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
pub(super) fn version_cmp(left: &str, right: &str) -> Option<Ordering> {
    Some(Version::parse(left)?.cmp(&Version::parse(right)?))
}
