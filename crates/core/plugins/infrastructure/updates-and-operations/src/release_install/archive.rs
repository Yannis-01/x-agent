//! Signed release containers produced by scripts/release.py.

use super::{Build, MAX_ARCHIVE, installation::update_tool_names, invalid};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::Path,
    time::SystemTime,
};
use zip::{CompressionMethod, ZipArchive};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod tar_zst;

const MAX_ENTRIES: usize = 513;
const MAX_METADATA: u64 = 1024 * 1024;
const MANIFEST: &str = "release.json";
const BUILD_TIME_COMMENT: &[u8] = b"CodeAgent-Build-Time: ";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArchiveFormat {
    Zip,
    TarZst,
}

impl ArchiveFormat {
    pub(crate) fn detect(mut source: impl Read) -> io::Result<Self> {
        let mut magic = [0; 4];
        source.read_exact(&mut magic)?;
        Ok(if magic == [0x28, 0xb5, 0x2f, 0xfd] {
            Self::TarZst
        } else {
            Self::Zip
        })
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        if name.ends_with(".zip") {
            Some(Self::Zip)
        } else if name.ends_with(".tar.zst") {
            Some(Self::TarZst)
        } else {
            None
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::TarZst => "tar.zst",
        }
    }

    pub(crate) fn supported(self) -> bool {
        self == Self::Zip || cfg!(any(target_os = "linux", target_os = "macos"))
    }

    fn signature_domain(self) -> &'static [u8] {
        match self {
            Self::Zip => b"codeagent.release-zip.v1\0",
            Self::TarZst => b"codeagent.release-tar-zst.v1\0",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format_version: u32,
    tui_revision: Option<String>,
    target: String,
    version: String,
    revision: String,
    source_dirty: bool,
    rustc: String,
    #[serde(default, deserialize_with = "read_expiration")]
    expires_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "unique_entries")]
    files: BTreeMap<String, String>,
}

impl Manifest {
    fn desktop_product(&self) -> bool {
        let suffix = std::env::consts::EXE_SUFFIX;
        self.format_version == 2
            && self.tui_revision.as_ref().is_some_and(|revision| {
                revision.len() == 40
                    && revision
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
            && self.files.len() == 2
            && self.files.contains_key(&format!("bin/codeagent{suffix}"))
            && self
                .files
                .contains_key(&format!("bin/tui/codeagent-tui{suffix}"))
    }

    fn supported_layout(&self, names: &BTreeSet<String>) -> bool {
        self.desktop_product()
            || (self.format_version == 1 && self.tui_revision.is_none() && valid_layout(names))
    }

    fn check_validity(&self, build_time: Option<&str>) -> io::Result<()> {
        if let Some(deadline) = self.expires_at {
            if build_time
                .and_then(parse_release_time)
                .is_some_and(|built| deadline <= built)
            {
                return Err(invalid(
                    "release expiration must be later than its build time",
                ));
            }
            if DateTime::<Utc>::from(SystemTime::now()) >= deadline {
                return Err(io::Error::new(io::ErrorKind::InvalidData, ExpiredArchive));
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct ExpiredArchive;

impl fmt::Display for ExpiredArchive {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("release archive has expired")
    }
}

impl std::error::Error for ExpiredArchive {}

pub(super) fn is_expired(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|cause| cause.is::<ExpiredArchive>())
}

/// Resolve only an installed native desktop entry whose signed manifest names this build.
pub(super) fn has_desktop_entry(directory: &Path, build: &Build) -> io::Result<bool> {
    let path = directory.join(MANIFEST);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(invalid("release manifest must be a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    let manifest: Manifest = serde_json::from_slice(&strict_read(&path, MAX_METADATA)?)?;
    Ok(manifest.desktop_product()
        && manifest.target == super::native_target()
        && manifest.version == build.version
        && manifest.revision == build.commit_id)
}

pub(super) fn check_staged_manifest(
    directory: &Path,
    build: &Build,
    required: bool,
) -> io::Result<bool> {
    let path = directory.join(MANIFEST);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return Err(invalid("staged release manifest is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !required => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(invalid("staged release manifest is missing"));
        }
        Err(error) => return Err(error),
    }
    let manifest: Manifest = serde_json::from_slice(&strict_read(&path, MAX_METADATA)?)?;
    if !(manifest.format_version == 1 && manifest.tui_revision.is_none()
        || manifest.desktop_product())
        || manifest.version != build.version
        || manifest.revision != build.commit_id
        || manifest.target != super::native_target()
    {
        return Err(invalid(
            "staged release manifest does not identify its build",
        ));
    }
    manifest.check_validity(None)?;
    Ok(manifest.expires_at.is_some())
}

pub(super) struct VerifiedArchive {
    payload: Payload,
    manifest: Manifest,
    manifest_bytes: Vec<u8>,
    build_time: Option<String>,
    digest: [u8; 32],
}

enum Payload {
    Zip(ZipArchive<File>),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    TarZst(tar_zst::Container),
}

#[derive(Default)]
struct MemberList {
    names: BTreeSet<String>,
    portable_names: BTreeSet<String>,
    total: u64,
}

impl MemberList {
    fn push(&mut self, name: &str, size: u64) -> io::Result<()> {
        if self.names.len() >= MAX_ENTRIES
            || !safe_name(name)
            || (matches!(
                name,
                MANIFEST
                    | "config/plugin-trust-roots.json"
                    | "proto/codeagent/v1/descriptor.sha256"
            ) && size > MAX_METADATA)
            || !self.names.insert(name.to_owned())
            || !self.portable_names.insert(name.to_ascii_lowercase())
        {
            return Err(invalid("unsafe or duplicate release archive member"));
        }
        self.total = self
            .total
            .checked_add(size)
            .filter(|size| *size <= MAX_ARCHIVE)
            .ok_or_else(|| invalid("release archive expands beyond size limit"))?;
        Ok(())
    }
}

struct IndexedPayload {
    payload: Payload,
    names: BTreeSet<String>,
    manifest_bytes: Vec<u8>,
    build_time: Option<String>,
}

impl VerifiedArchive {
    pub(super) fn open(
        mut archive: impl Read,
        signature: &[u8; 64],
        public_key: &[u8; 32],
        sha256: Option<&str>,
        scratch: &Path,
    ) -> io::Result<Self> {
        let mut snapshot = tempfile::tempfile_in(scratch)?;
        let mut hash = Sha256::new();
        transfer(&mut archive, &mut snapshot, &mut hash, MAX_ARCHIVE)?;
        let digest = hash.finalize();
        if sha256.is_some_and(|expected| !hex::encode(digest).eq_ignore_ascii_case(expected)) {
            return Err(invalid("release archive checksum does not match"));
        }
        snapshot.rewind()?;
        let format = ArchiveFormat::detect(&mut snapshot)?;
        verify_signature(format, digest.as_ref(), signature, public_key)?;
        snapshot.rewind()?;
        let IndexedPayload {
            payload,
            mut names,
            manifest_bytes,
            build_time,
        } = match format {
            ArchiveFormat::Zip => index_zip(snapshot)?,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            ArchiveFormat::TarZst => tar_zst::index(snapshot, scratch)?,
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            ArchiveFormat::TarZst => return Err(invalid("tar.zst releases require a Unix target")),
        };
        let manifest: Manifest = serde_json::from_slice(&manifest_bytes)?;
        if !names.remove(MANIFEST)
            || manifest.target != super::native_target()
            || manifest.source_dirty
            || !manifest.rustc.starts_with("rustc ")
            || manifest.rustc.len() > 160
            || names.iter().ne(manifest.files.keys())
            || manifest
                .files
                .values()
                .any(|digest| !canonical_digest(digest))
            || !manifest.supported_layout(&names)
        {
            return Err(invalid(
                "unexpected release manifest, target or member list",
            ));
        }
        Build::new(&manifest.version, &manifest.revision)?;
        manifest.check_validity(build_time.as_deref())?;
        Ok(Self {
            payload,
            manifest,
            manifest_bytes,
            build_time,
            digest: digest.into(),
        })
    }

    pub(super) fn digest(&self) -> [u8; 32] {
        self.digest
    }

    pub(super) fn build(&self) -> Build {
        Build {
            version: self.manifest.version.clone(),
            commit_id: self.manifest.revision.clone(),
        }
    }

    pub(super) fn build_time(&self) -> Option<&str> {
        self.build_time.as_deref()
    }

    pub(super) fn ensure_fresh(&self) -> io::Result<()> {
        self.manifest.check_validity(None)
    }

    pub(super) fn has_expiration(&self) -> bool {
        self.manifest.expires_at.is_some()
    }

    pub(super) fn extract(&mut self, target: &Path) -> io::Result<()> {
        for (name, expected) in &self.manifest.files {
            self.payload.extract_member(target, name, expected)?;
        }
        let mut manifest = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target.join(MANIFEST))?;
        manifest.write_all(&self.manifest_bytes)?;
        manifest.sync_all()?;
        Ok(())
    }

    pub(super) fn extract_update_tools(&mut self, target: &Path) -> io::Result<()> {
        for name in update_tool_names() {
            let name = format!("bin/{name}");
            let expected = self.manifest.files.get(&name).ok_or_else(|| {
                invalid("tool refresh archive must include the launcher and updater")
            })?;
            self.payload.extract_member(target, &name, expected)?;
        }
        Ok(())
    }

    pub(super) fn matches_existing(&self, target: &Path) -> io::Result<bool> {
        for (name, expected) in &self.manifest.files {
            let path = target.join(name);
            if fs::symlink_metadata(&path)?.file_type().is_symlink() || !path.is_file() {
                return Ok(false);
            }
            let mut hash = Sha256::new();
            transfer(
                &mut File::open(path)?,
                &mut io::sink(),
                &mut hash,
                MAX_ARCHIVE,
            )?;
            if hex::encode(hash.finalize()) != *expected {
                return Ok(false);
            }
        }
        let existing = target.join(MANIFEST);
        Ok(fs::symlink_metadata(&existing)?.is_file()
            && strict_read(&existing, MAX_METADATA)? == self.manifest_bytes)
    }
}

impl Payload {
    fn extract_member(&mut self, target: &Path, name: &str, expected: &str) -> io::Result<()> {
        match self {
            Self::Zip(zip) => {
                let mut item = zip.by_name(name)?;
                write_member(target, name, expected, item.size(), &mut item)
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::TarZst(container) => {
                let mut item = container.member(name)?;
                write_member(target, name, expected, item.limit(), &mut item)
            }
        }
    }
}

fn index_zip(snapshot: File) -> io::Result<IndexedPayload> {
    let mut zip = ZipArchive::new(snapshot)?;
    let mut members = MemberList::default();
    for index in 0..zip.len() {
        let member = zip.by_index(index)?;
        let decoded_name = member.name()?;
        let name = decoded_name.as_ref();
        if member.name_raw() != name.as_bytes()
            || member.is_dir()
            || member.encrypted()
            || member.unix_mode() != Some(0o100000 | mode(name))
            || member.compression() != CompressionMethod::Stored
        {
            return Err(invalid("unsafe release ZIP member"));
        }
        members.push(name, member.size())?;
    }
    let mut manifest_bytes = Vec::new();
    zip.by_name(MANIFEST)?
        .take(MAX_METADATA + 1)
        .read_to_end(&mut manifest_bytes)?;
    let build_time = archive_build_time(zip.comment())?;
    Ok(IndexedPayload {
        payload: Payload::Zip(zip),
        names: members.names,
        manifest_bytes,
        build_time,
    })
}

fn mode(name: &str) -> u32 {
    if name.starts_with("bin/") {
        0o755
    } else {
        0o644
    }
}

fn write_member(
    target: &Path,
    name: &str,
    expected: &str,
    size: u64,
    item: &mut impl Read,
) -> io::Result<()> {
    let path = target.join(name);
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| invalid("missing release member directory"))?,
    )?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let mut hash = Sha256::new();
    let count = transfer(item, &mut file, &mut hash, size)?;
    if count != size || hex::encode(hash.finalize()) != expected {
        return Err(invalid("release payload checksum does not match"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode(name)))?;
    }
    file.sync_all()
}

fn archive_build_time(comment: &[u8]) -> io::Result<Option<String>> {
    let Some(value) = comment.strip_prefix(BUILD_TIME_COMMENT) else {
        return Ok(None);
    };
    let value = std::str::from_utf8(value)
        .ok()
        .filter(|value| parse_release_time(value).is_some())
        .ok_or_else(|| invalid("invalid release build time in ZIP comment"))?;
    Ok(Some(value.to_owned()))
}

fn parse_release_time(value: &str) -> Option<DateTime<Utc>> {
    if value.len() != 20 {
        return None;
    }
    let instant = DateTime::parse_from_rfc3339(value).ok()?.to_utc();
    (instant.year() > 0
        && instant.timestamp_subsec_nanos() == 0
        && instant.to_rfc3339_opts(SecondsFormat::Secs, true) == value)
        .then_some(instant)
}

fn read_expiration<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DateTime<Utc>>, D::Error> {
    let value = String::deserialize(deserializer)?;
    parse_release_time(&value)
        .map(Some)
        .ok_or_else(|| de::Error::custom("release expiration must use UTC RFC 3339 seconds"))
}

pub(crate) fn verify_signature(
    format: ArchiveFormat,
    digest: &[u8; 32],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> io::Result<()> {
    verify_digest_signature(format.signature_domain(), digest, signature, public_key)
}

pub(super) fn verify_digest_signature(
    domain: &[u8],
    digest: &[u8; 32],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> io::Result<()> {
    let key =
        VerifyingKey::from_bytes(public_key).map_err(|_| invalid("invalid release public key"))?;
    let mut message = Vec::with_capacity(domain.len() + digest.len());
    message.extend_from_slice(domain);
    message.extend_from_slice(digest);
    key.verify_strict(&message, &Signature::from_bytes(signature))
        .map_err(|_| invalid("release signature does not match"))
}

pub(super) fn strict_read(path: &Path, maximum: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err(invalid("release metadata exceeds limit"));
    }
    Ok(bytes)
}

fn transfer(
    input: &mut impl Read,
    output: &mut impl Write,
    hash: &mut Sha256,
    maximum: u64,
) -> io::Result<u64> {
    let mut buffer = [0; 64 * 1024];
    let mut total = 0u64;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            return Ok(total);
        }
        total = total
            .checked_add(count as u64)
            .filter(|total| *total <= maximum)
            .ok_or_else(|| invalid("release payload exceeds size limit"))?;
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
}

fn canonical_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn valid_layout(names: &BTreeSet<String>) -> bool {
    let suffix = std::env::consts::EXE_SUFFIX;
    let binaries = ["codeagent-server", "codeagent-client", "codeagent-tui"]
        .map(|name| format!("bin/{name}{suffix}"));
    let tools = update_tool_names().map(|name| format!("bin/{name}"));
    let has_tools = tools.iter().any(|name| names.contains(name));
    let required = [
        "Cargo.lock",
        "config/default.yaml",
        "config/plugin-trust-roots.json",
        "docs/operations-and-delivery.md",
        "proto/codeagent/v1/descriptor.pb",
        "proto/codeagent/v1/descriptor.sha256",
        "proto/codeagent/v1/worker/worker.proto",
        "schemas/codeagent/v1/common/EventEnvelope.schema.json",
    ];
    binaries.iter().all(|name| names.contains(name))
        && (!has_tools || tools.iter().all(|name| names.contains(name)))
        && required.iter().all(|name| names.contains(*name))
        && names.iter().any(|name| name.starts_with("migrations/"))
        && names.iter().all(|name| {
            binaries.contains(name)
                || tools.contains(name)
                || required.contains(&name.as_str())
                || name
                    .strip_prefix("migrations/")
                    .is_some_and(|name| !name.contains('/') && name.ends_with(".sql"))
                || (name.starts_with("proto/codeagent/v1/") && name.ends_with(".proto"))
                || (name.starts_with("schemas/codeagent/v1/") && name.ends_with(".schema.json"))
        })
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 240
        && name.split('/').all(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.len() == 4
                    && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        })
}

fn unique_entries<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = BTreeMap<String, String>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("unique release member digests")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut entries = BTreeMap::new();
            while let Some((path, digest)) = map.next_entry()? {
                if entries.insert(path, digest).is_some() {
                    return Err(de::Error::custom("duplicate release member digest"));
                }
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_map(Entries)
}
