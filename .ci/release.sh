#!/usr/bin/env bash
set -euo pipefail

platform=$1
dist_dir="$2/dist/$platform"
mkdir -p "${CARGO_TARGET_DIR:-target}/$platform" "$2"
target_root=$(cd "${CARGO_TARGET_DIR:-target}/$platform" && pwd -P)
scratch=$(mktemp -d "$2/tui-$platform.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT

# The product TUI is built from its own workspace and Rust toolchain.
if [[ -n ${CODEAGENT_TUI_WORKSPACE:-} ]]; then
    tui=$(cd "$CODEAGENT_TUI_WORKSPACE" && pwd -P)
else
    tui="$scratch/CodeAgentTUI"
    git init -q "$tui"
    git -C "$tui" fetch -q --depth 1 "${CODEAGENT_TUI_REPOSITORY:-https://gitcode.com/rit-cac/CodeAgentTUI.git}" \
        "${CODEAGENT_TUI_REVISION:-5497b5f3f8586d3fbc14a7e9614a07db72cb5d83}"
    git -C "$tui" checkout -q --detach FETCH_HEAD
    tui=$(cd "$tui" && pwd -P)
fi
# Record the exact UI checkout next to the Cargo build output in the CI log.
git -C "$tui" rev-parse HEAD

suffix=
subdir=release
case "$platform" in
    linux-x86_64)
        target="${LINUX_X86_64_TARGET:-x86_64-unknown-linux-gnu}"
        host=$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r')
        [[ -n "$host" ]] || { echo "Cannot identify the Rust host architecture" >&2; exit 1; }
        if [[ "$host" == "$target" ]]; then
            build=(cargo build)
        else
            build=(cargo zigbuild --target "${LINUX_X86_64_ZIG_TARGET:-x86_64-unknown-linux-gnu.2.28}")
            subdir="$target/release"
        fi
        ;;
    linux-arm64)
        build=(cargo zigbuild --target "${LINUX_ARM64_ZIG_TARGET:-aarch64-unknown-linux-gnu.2.28}")
        subdir="${LINUX_ARM64_TARGET:-aarch64-unknown-linux-gnu}/release"
        ;;
    windows-x86_64)
        target="${WINDOWS_TARGET:-x86_64-pc-windows-msvc}"
        export XWIN_ARCH="${XWIN_ARCH:-x86_64}"
        build=(cargo xwin build --target "$target")
        subdir="$target/release"
        suffix=.exe
        ;;
    *) echo "Unknown release platform: $platform" >&2; exit 2 ;;
esac

CARGO_TARGET_DIR="$target_root" "${build[@]}" --release --locked -p codeagent-core --bin codeagent
(cd "$tui" && unset RUSTUP_TOOLCHAIN && CARGO_TARGET_DIR="$target_root/tui" \
    "${build[@]}" --release --locked -p codeagent-tui --bin codeagent-tui)

bundle="$scratch/product"
mkdir -p "$bundle/bin/tui"
install -m 755 "$target_root/$subdir/codeagent$suffix" "$bundle/bin/"
install -m 755 "$target_root/tui/$subdir/codeagent-tui$suffix" "$bundle/bin/tui/"
# Stage the complete product before replacing a previous CI artifact directory.
mkdir -p "$2/dist"
if [[ -e "$dist_dir" ]]; then mv -- "$dist_dir" "$scratch/previous"; fi
if ! mv -- "$bundle" "$dist_dir"; then
    if [[ -e "$scratch/previous" ]]; then mv -- "$scratch/previous" "$dist_dir"; fi
    exit 1
fi
