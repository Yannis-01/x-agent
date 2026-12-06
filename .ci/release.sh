#!/usr/bin/env bash
set -euo pipefail

platform=$1
dist_dir="$2/dist/$platform"
# Each Release needs its own host-profile build lock, including cross targets.
# Place every platform below the cache root managed by the Jenkins runner.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/$platform"
# The workspace defaults to apps/server; the distribution also ships four companion packages.
release_packages=(
    -p codeagent-core
    -p core-sdk
    -p agent-client-tui
    -p codeagent-plugin-extension-management
    -p codeagent-plugin-updates-and-operations
)
suffix=
case "$platform" in
    linux-x86_64)
        target="${LINUX_X86_64_TARGET:-x86_64-unknown-linux-gnu}"
        host=$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r')
        if [[ -z "$host" ]]; then
            echo "Cannot identify the Rust host architecture" >&2
            exit 1
        fi
        if [[ "$host" == "$target" ]]; then
            cargo build --release --locked --bins "${release_packages[@]}"
            out_dir="$CARGO_TARGET_DIR/release"
        else
            cargo zigbuild --release --target "${LINUX_X86_64_ZIG_TARGET:-x86_64-unknown-linux-gnu.2.28}" --locked --bins "${release_packages[@]}"
            out_dir="$CARGO_TARGET_DIR/$target/release"
        fi
        ;;
    linux-arm64)
        cargo zigbuild --release --target "${LINUX_ARM64_ZIG_TARGET:-aarch64-unknown-linux-gnu.2.28}" --locked --bins "${release_packages[@]}"
        out_dir="$CARGO_TARGET_DIR/${LINUX_ARM64_TARGET:-aarch64-unknown-linux-gnu}/release"
        ;;
    windows-x86_64)
        target="${WINDOWS_TARGET:-x86_64-pc-windows-msvc}"
        XWIN_ARCH="${XWIN_ARCH:-x86_64}" cargo xwin build --release --target "$target" --locked --bins "${release_packages[@]}"
        out_dir="$CARGO_TARGET_DIR/$target/release"
        suffix=.exe
        ;;
    *)
        echo "Unknown release platform: $platform" >&2
        exit 2
        ;;
esac

# Publish one complete flat toolset, including when this output directory is reused.
mkdir -p "$2/dist"
staging=$(mktemp -d "$2/dist-$platform.XXXXXXXX")
trap 'rm -rf -- "$staging"' EXIT
mkdir "$staging/product"
missing=()
for name in codeagent codeagent-server codeagent-client codeagent-tui codeagent-plugin-pack codeagent-updater codeagent-launcher; do
    path="$out_dir/$name$suffix"
    if [[ -f "$path" ]] && { [[ -n "$suffix" && -s "$path" ]] || [[ -z "$suffix" && -x "$path" ]]; }; then
        cp -- "$path" "$staging/product/"
    else
        missing+=("$path")
    fi
done
if (( ${#missing[@]} )); then
    printf 'Missing or invalid release artifact: %s\n' "${missing[@]}" >&2
    exit 1
fi
if [[ -e "$dist_dir" ]]; then mv -- "$dist_dir" "$staging/previous"; fi
if ! mv -- "$staging/product" "$dist_dir"; then
    if [[ -e "$staging/previous" ]]; then mv -- "$staging/previous" "$dist_dir"; fi
    exit 1
fi
