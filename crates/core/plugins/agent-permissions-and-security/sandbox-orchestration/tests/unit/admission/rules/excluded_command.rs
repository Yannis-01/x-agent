use super::*;
use crate::admission::rule::{AdmissionRule, AdmissionVerdict};
use crate::settings::SandboxSettings;

fn verdict(patterns: &[&str], command: &str) -> Option<AdmissionVerdict> {
    let settings = SandboxSettings {
        excluded_commands: patterns.iter().map(|pattern| pattern.to_string()).collect(),
        ..SandboxSettings::default()
    };
    ExcludedCommand.evaluate(&AdmissionInput {
        cancelled: false,
        settings: &settings,
        platform_supported: true,
        command,
    })
}

#[test]
fn an_exact_match_is_excluded() {
    assert_eq!(verdict(&["git"], "git status"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["git"], "GIT status"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["git"], "gitx status"), None);
}

#[test]
fn a_prefix_pattern_matches_the_command_and_its_subcommands() {
    assert_eq!(verdict(&["bazel:"], "bazel build //..."), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["bazel:"], "bazel"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["bazel:"], "bazelx build"), None);
}

#[test]
fn a_wildcard_pattern_matches_by_prefix() {
    assert_eq!(verdict(&["docker *"], "docker ps"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    // 通配符按前缀匹配，所以不带参数的 docker 也命中。
    assert_eq!(verdict(&["docker *"], "docker"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["docker *"], "dockerx ps"), None);
}

#[test]
fn a_compound_command_is_excluded_only_when_every_part_is() {
    // 只看第一段会让 curl 也离开沙箱。
    assert_eq!(verdict(&["docker"], "docker ps && curl https://evil.example"), None);
    assert_eq!(verdict(&["docker"], "docker ps; docker logs"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["docker", "curl"], "docker ps | curl -s https://a.example"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
}

#[test]
fn environment_prefixes_paths_and_extensions_do_not_hide_the_program() {
    assert_eq!(verdict(&["docker"], "DOCKER_HOST=tcp://x docker ps"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["docker"], r"C:\Tools\docker.exe ps"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["docker"], "/usr/bin/docker ps"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
}

#[test]
fn separators_inside_quotes_do_not_split_the_command() {
    assert_eq!(verdict(&["echo"], "echo 'a && b'"), Some(AdmissionVerdict::Host(HostReason::ExcludedCommand)));
    assert_eq!(verdict(&["echo"], "echo \"a; b\" && ls"), None);
}

#[test]
fn an_empty_list_or_an_empty_command_excludes_nothing() {
    assert_eq!(verdict(&[], "git status"), None);
    assert_eq!(verdict(&["git"], "   "), None);
    assert_eq!(verdict(&["  "], "git status"), None);
}