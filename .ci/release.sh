#!/usr/bin/env bash
set -euo pipefail

platform=$1
dist_dir="$2/dist/$platform"
# Each Release needs its own host-profile build lock, including cross targets.
# Place every platform below the cache root managed by the Jenkins runner.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/$platform"
binaries=(
    codeagent codeagent-core codeagent-server codeagent-client
    codeagent-tui codeagent-plugin-pack codeagent-updater codeagent-launcher
)
# The release includes binaries outside the workspace default members.
build_args=(--release --locked --workspace)
for name in "${binaries[@]}"; do
    build_args+=(--bin "$name")
done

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
            cargo build "${build_args[@]}"
            out_dir="$CARGO_TARGET_DIR/release"
        else
            cargo zigbuild --target "${LINUX_X86_64_ZIG_TARGET:-x86_64-unknown-linux-gnu.2.28}" "${build_args[@]}"
            out_dir="$CARGO_TARGET_DIR/$target/release"
        fi
        ;;
    linux-arm64)
        cargo zigbuild --target "${LINUX_ARM64_ZIG_TARGET:-aarch64-unknown-linux-gnu.2.28}" "${build_args[@]}"
        out_dir="$CARGO_TARGET_DIR/${LINUX_ARM64_TARGET:-aarch64-unknown-linux-gnu}/release"
        ;;
    windows-x86_64)
        target="${WINDOWS_TARGET:-x86_64-pc-windows-msvc}"
        XWIN_ARCH="${XWIN_ARCH:-x86_64}" cargo xwin build --target "$target" "${build_args[@]}"
        out_dir="$CARGO_TARGET_DIR/$target/release"
        suffix=.exe
        ;;
    *)
        echo "Unknown release platform: $platform" >&2
        exit 2
        ;;
esac

mkdir -p "$dist_dir"
missing=()
for name in "${binaries[@]}"; do
    path="$out_dir/$name$suffix"
    if [[ -f "$path" ]] && { [[ -n "$suffix" && -s "$path" ]] || [[ -z "$suffix" && -x "$path" ]]; }; then
        cp -- "$path" "$dist_dir/"
    else
        missing+=("$path")
    fi
done
if (( ${#missing[@]} )); then
    printf 'Missing or invalid release artifact: %s\n' "${missing[@]}" >&2
    exit 1
fi
