use super::{
    ReleaseQueryConfig,
    backend::{ForceRule, valid_url},
    download::{downloadable_archive, legacy_installer_kind},
};
use crate::release_install::{InstallerKind, ReleaseSelection};
use crate::release_version::ReleaseVersion;
use chrono::{DateTime, NaiveDateTime, Utc};
use std::{cmp::Ordering, time::SystemTime};
use updates_and_operations_contracts::updates::ReleasePackage;
use url::Url;

#[cfg(test)]
#[path = "../../tests/unit/releases/policy/tests.rs"]
mod tests;

#[derive(Default)]
pub(super) struct ForceSelection {
    pub target: Option<ReleasePackage>,
    pub cleared: bool,
}

impl ForceRule {
    pub(super) fn selection(&self, config: &ReleaseQueryConfig) -> ForceSelection {
        if self.code.is_some_and(|code| code != 200) {
            return ForceSelection::default();
        }
        let Some(payload) = self.data.as_ref() else {
            return ForceSelection::default();
        };
        if payload.as_deref().is_none_or(|raw| raw.trim().is_empty())
            || self.disable_deadline().is_some()
        {
            return ForceSelection {
                target: None,
                cleared: true,
            };
        }
        let Some(package) = payload
            .as_deref()
            .and_then(|raw| self.declared_target(raw, config))
        else {
            return ForceSelection::default();
        };
        let current = forced_target_is_current(&package, config);
        let stale = timestamp_opt(&package.build_time)
            .zip(timestamp_opt(&config.build_time))
            .is_some_and(|(target, current)| target <= current);
        let cleared = (current || stale) && valid_forced_identity(&package);
        ForceSelection {
            target: (!stale || current).then_some(package),
            cleared,
        }
    }

    fn declared_target(&self, raw: &str, config: &ReleaseQueryConfig) -> Option<ReleasePackage> {
        let url = Url::parse(raw).ok()?;
        let version = self.package_version.as_deref()?;
        ReleaseVersion::parse(version)?;
        let package_type = self.package_type.as_deref().unwrap_or_else(|| {
            if corefull_type(&config.package_type) == "windows-corefull"
                && url.path().to_ascii_lowercase().ends_with(".exe")
            {
                "Windows"
            } else {
                config.package_type.as_str()
            }
        });
        if !valid_url(&url) || !matches_platform(package_type, &config.package_type) {
            return None;
        }
        Some(ReleasePackage {
            version: version.to_owned(),
            package_type: package_type.to_owned(),
            download_url: url.into(),
            signature_url: self.signature_url.clone(),
            package_name: String::new(),
            tag: None,
            create_time: None,
            commit_id: self.commit_id.clone(),
            build_time: self.build_time.clone(),
            sha256: self.sha256.clone(),
            gray_group: self.gray_group.clone(),
            release_notes: self.release_notes.clone(),
        })
    }

    pub(super) fn disabled_at(&self, now: SystemTime) -> Option<String> {
        let (raw, deadline) = self.disable_deadline()?;
        let now = DateTime::<Utc>::from(now);
        let remaining = deadline - now;
        (remaining >= chrono::TimeDelta::zero() && remaining <= chrono::TimeDelta::days(7))
            .then(|| raw.to_owned())
    }

    pub(super) fn disable_deadline(&self) -> Option<(&str, DateTime<Utc>)> {
        if self.code.is_some_and(|code| code != 200) {
            return None;
        }
        let raw = self.data.as_ref()?.as_deref()?;
        Some((raw, timestamp(raw)?))
    }
}

pub(super) fn valid_forced_identity(package: &ReleasePackage) -> bool {
    ReleaseSelection::new(package.version.clone(), package.commit_id.clone()).is_ok()
        && package.sha256.as_deref().is_none_or(|digest| {
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

pub(super) fn forced_target_is_current(
    package: &ReleasePackage,
    config: &ReleaseQueryConfig,
) -> bool {
    package.version == config.version
        && match (&package.commit_id, &config.commit_id) {
            (Some(candidate), Some(current)) => same_commit(candidate, current),
            (None, None) => true,
            _ => false,
        }
}

pub(super) fn ordinary_offer(
    packages: Vec<ReleasePackage>,
    config: &ReleaseQueryConfig,
) -> Option<ReleasePackage> {
    let current = ReleaseVersion::parse(&config.version)?;
    choose_package(packages, config, |package| {
        ReleaseVersion::parse(&package.version).is_some_and(|version| version > current)
    })
}

pub(super) fn supports_installer_fallback(package_type: &str) -> bool {
    let kind = package_type.to_ascii_lowercase();
    kind.strip_suffix("-corefull").is_some_and(|platform| {
        if platform == "windows" {
            InstallerKind::Windows.supported()
        } else {
            InstallerKind::from_linux_package(platform).is_some_and(InstallerKind::supported)
        }
    })
}

pub(super) fn legacy_installer_fallback(
    packages: Vec<ReleasePackage>,
    config: &ReleaseQueryConfig,
    preferred: &ReleasePackage,
) -> Option<ReleasePackage> {
    let channel = |package: &ReleasePackage| {
        package
            .tag
            .as_deref()
            .is_some_and(|tag| tag.eq_ignore_ascii_case("gray"))
    };
    let mut installer = choose_package(packages, config, |candidate| {
        candidate.version == preferred.version
            && channel(candidate) == channel(preferred)
            && candidate.gray_group == preferred.gray_group
            && candidate
                .commit_id
                .as_deref()
                .zip(preferred.commit_id.as_deref())
                .is_none_or(|(candidate, preferred)| same_commit(candidate, preferred))
            && Url::parse(&candidate.download_url).is_ok_and(|url| {
                legacy_installer_kind(url.path(), &candidate.package_type).is_some()
            })
    })?;
    if let Some(preferred) = &preferred.commit_id
        && installer
            .commit_id
            .as_ref()
            .is_none_or(|commit| commit.len() < preferred.len())
    {
        installer.commit_id = Some(preferred.clone());
    }
    Some(installer)
}

pub(super) fn silent_rebuild(
    packages: Vec<ReleasePackage>,
    config: &ReleaseQueryConfig,
) -> Option<ReleasePackage> {
    let current = ReleaseVersion::parse(&config.version)?;
    choose_package(packages, config, |package| {
        supports_silent(package)
            && ReleaseVersion::parse(&package.version).is_some_and(|version| version == current)
            && newer_rebuild(package, config)
    })
}

pub(super) fn silent_offer(
    packages: Vec<ReleasePackage>,
    config: &ReleaseQueryConfig,
) -> Option<ReleasePackage> {
    let current = ReleaseVersion::parse(&config.version)?;
    choose_package(packages, config, |package| {
        supports_silent(package)
            && ReleaseVersion::parse(&package.version).is_some_and(|version| {
                version > current || (version == current && newer_rebuild(package, config))
            })
    })
}

fn newer_rebuild(package: &ReleasePackage, config: &ReleaseQueryConfig) -> bool {
    let different_commit = config
        .commit_id
        .as_deref()
        .zip(package.commit_id.as_deref())
        .is_some_and(|(current, candidate)| !same_commit(current, candidate));
    let newer_time = timestamp_opt(&config.build_time)
        .zip(timestamp_opt(&package.build_time).or_else(|| timestamp_opt(&package.create_time)))
        .is_some_and(|(current, candidate)| candidate > current);
    different_commit && newer_time
}

pub(super) fn supports_silent(package: &ReleasePackage) -> bool {
    Url::parse(&package.download_url).is_ok_and(|url| {
        valid_url(&url)
            && downloadable_archive(url.path(), &package.package_type)
            && (url.query().is_none() || package.signature_url.is_some())
    })
}

pub(crate) fn same_commit(left: &str, right: &str) -> bool {
    let common = left.len().min(right.len());
    common >= 7 && left.as_bytes()[..common].eq_ignore_ascii_case(&right.as_bytes()[..common])
}

fn choose_package(
    packages: Vec<ReleasePackage>,
    config: &ReleaseQueryConfig,
    eligible: impl Fn(&ReleasePackage) -> bool,
) -> Option<ReleasePackage> {
    let packages: Vec<_> = packages
        .into_iter()
        .filter(|package| {
            matches_platform(&package.package_type, &config.package_type)
                && Url::parse(&package.download_url).is_ok_and(|url| valid_url(&url))
                && ReleaseVersion::parse(&package.version).is_some()
                && package.tag.as_deref().is_none_or(|tag| {
                    tag.eq_ignore_ascii_case("stable") || tag.eq_ignore_ascii_case("gray")
                })
                && eligible(package)
        })
        .collect();
    let full_type = corefull_type(&config.package_type);
    let has_full = packages
        .iter()
        .any(|package| package.package_type.eq_ignore_ascii_case(&full_type));
    let group = packages
        .into_iter()
        .filter(|package| !has_full || package.package_type.eq_ignore_ascii_case(&full_type));
    let mut stable = None;
    let mut gray = None;
    for package in group {
        match package.tag.as_deref() {
            Some(tag) if tag.eq_ignore_ascii_case("gray") => keep_latest(&mut gray, package),
            Some(tag) if !tag.eq_ignore_ascii_case("stable") => {}
            _ => keep_latest(&mut stable, package),
        }
    }
    match (stable, gray) {
        (Some(stable), Some(gray)) if !new_enough_for_gray(&gray, &stable) => Some(stable),
        (_, Some(gray)) => Some(gray),
        (Some(stable), None) => Some(stable),
        (None, None) => None,
    }
}

pub(super) fn latest_authorized_version<'a>(
    packages: &'a [ReleasePackage],
    config: &ReleaseQueryConfig,
) -> Option<&'a str> {
    packages
        .iter()
        .filter(|package| matches_platform(&package.package_type, &config.package_type))
        .filter_map(|package| {
            Some((
                ReleaseVersion::parse(&package.version)?,
                package.version.as_str(),
            ))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, version)| version)
}

pub(super) fn rollback_package(
    packages: &[ReleasePackage],
    config: &ReleaseQueryConfig,
    version: &str,
) -> Option<ReleasePackage> {
    let version = ReleaseVersion::parse(version)?;
    let full_type = corefull_type(&config.package_type);
    packages
        .iter()
        .filter(|package| {
            matches_platform(&package.package_type, &config.package_type)
                && ReleaseVersion::parse(&package.version).is_some_and(|value| value == version)
                && Url::parse(&package.download_url).is_ok_and(|url| valid_url(&url))
        })
        .max_by_key(|package| {
            (
                package.package_type.eq_ignore_ascii_case(&full_type),
                timestamp_opt(&package.create_time),
            )
        })
        .cloned()
}

pub(super) fn within_authorized_version(current: &str, authorized: &str) -> bool {
    ReleaseVersion::parse(current)
        .zip(ReleaseVersion::parse(authorized))
        .is_some_and(|(current, authorized)| current <= authorized)
}

pub(crate) fn matches_platform(package_type: &str, configured_type: &str) -> bool {
    let corefull = corefull_type(configured_type);
    let plain = &corefull[..corefull.len() - "-corefull".len()];
    package_type.eq_ignore_ascii_case(&corefull)
        || package_type.eq_ignore_ascii_case(plain)
        || plain == "windows" && is_nsis_type(&package_type.to_ascii_lowercase())
}

pub(super) fn is_nsis_type(lowercase: &str) -> bool {
    lowercase == "nsis"
        || (lowercase.starts_with("windows")
            && lowercase.contains("nsis")
            && !lowercase.ends_with("-corefull"))
}

fn corefull_type(package_type: &str) -> String {
    let kind = package_type.to_ascii_lowercase();
    if kind.ends_with("-corefull") {
        kind
    } else {
        format!("{kind}-corefull")
    }
}

fn keep_latest(slot: &mut Option<ReleasePackage>, candidate: ReleasePackage) {
    if slot.as_ref().is_none_or(|current| {
        ReleaseVersion::parse(&candidate.version)
            .cmp(&ReleaseVersion::parse(&current.version))
            .then_with(|| {
                timestamp_opt(&candidate.create_time).cmp(&timestamp_opt(&current.create_time))
            })
            == Ordering::Greater
    }) {
        *slot = Some(candidate);
    }
}

fn new_enough_for_gray(gray: &ReleasePackage, stable: &ReleasePackage) -> bool {
    timestamp_opt(&gray.create_time)
        .zip(timestamp_opt(&stable.create_time))
        .is_some_and(|(gray, stable)| gray >= stable)
}

fn timestamp_opt(value: &Option<String>) -> Option<DateTime<Utc>> {
    timestamp(value.as_deref()?)
}

fn timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|time| time.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|time| time.and_utc())
        })
}
