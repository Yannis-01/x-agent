//! Version precedence shared by the release catalog and local update executor.

use semver::{Prerelease, Version};

/// Check whether a product version is a valid release identifier.
pub fn valid_release_version(version: &str) -> bool {
    ReleaseVersion::parse(version).is_some()
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ReleaseVersion {
    tier: ReleaseTier,
    fields: [u64; 7],
    prerelease: Prerelease,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum ReleaseTier {
    Alpha,
    Prod,
    Regular,
}

impl ReleaseVersion {
    pub(crate) fn parse(version: &str) -> Option<Self> {
        if version.len() > 128 {
            return None;
        }
        let raw = version.strip_prefix('v').unwrap_or(version);
        let (tier, number) = match raw.split_once('-') {
            Some(("alpha", rest)) | Some((rest, "alpha")) => (ReleaseTier::Alpha, rest),
            Some(("prod", rest)) | Some((rest, "prod")) => (ReleaseTier::Prod, rest),
            _ => (ReleaseTier::Regular, raw),
        };
        if let Some(fields) = calendar_fields(number) {
            return Some(Self {
                tier,
                fields,
                prerelease: Prerelease::EMPTY,
            });
        }
        let version = Version::parse(number).ok()?;
        let tier = match (tier, version.pre.as_str().split('.').next()) {
            (ReleaseTier::Regular, Some("alpha")) => ReleaseTier::Alpha,
            (ReleaseTier::Regular, Some("prod")) => ReleaseTier::Prod,
            (tier, _) => tier,
        };
        Some(Self {
            tier,
            fields: [version.major, 0, version.minor, version.patch, 0, 0, 0],
            prerelease: version.pre,
        })
    }
}

fn calendar_fields(number: &str) -> Option<[u64; 7]> {
    if !number
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    let fields = number
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let [major, year @ 1900..=9999, minor, patch, builds @ ..] = fields.as_slice() else {
        return None;
    };
    if builds.len() > 3 {
        return None;
    }
    let mut fields = [*major, *year, *minor, *patch, 0, 0, 0];
    fields[4..4 + builds.len()].copy_from_slice(builds);
    Some(fields)
}
