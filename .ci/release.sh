#!/usr/bin/env bash
set -euo pipefail

platform=$1
dist_dir="$2/dist/$platform"
# Each Release needs its own host-profile build lock, including cross targets.
# Place every platform below the cache root managed by the Jenkins runner.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}/$platform"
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
            runWithLog --name "Linux x86_64 Release Build" cargo-build-linux-x86_64.log \
                cargo build --release --locked
            out_dir="$CARGO_TARGET_DIR/release"
        else
            runWithLog --name "Linux x86_64 Release Build" cargo-build-linux-x86_64.log \
                cargo zigbuild --release --target "${LINUX_X86_64_ZIG_TARGET:-x86_64-unknown-linux-gnu.2.28}" --locked
            out_dir="$CARGO_TARGET_DIR/$target/release"
        fi
        ;;
    linux-arm64)
        runWithLog --name "Linux ARM64 Release Build" cargo-build-linux-arm64.log \
            cargo zigbuild --release --target "${LINUX_ARM64_ZIG_TARGET:-aarch64-unknown-linux-gnu.2.28}" --locked
        out_dir="$CARGO_TARGET_DIR/${LINUX_ARM64_TARGET:-aarch64-unknown-linux-gnu}/release"
        ;;
    windows-x86_64)
        target="${WINDOWS_TARGET:-x86_64-pc-windows-msvc}"
        XWIN_ARCH="${XWIN_ARCH:-x86_64}" runWithLog --name "Windows x86_64 Release Build (.exe)" cargo-build-windows-x86_64.log \
            cargo xwin build --release --target "$target" --locked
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
for name in codeagent codeagent-core codeagent-server codeagent-client codeagent-tui codeagent-plugin-pack codeagent-updater codeagent-launcher; do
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
