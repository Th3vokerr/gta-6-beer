#!/usr/bin/env bash
# Builds the Linux launcher (beer-launcher) on x86-64 Linux and, given the
# Windows release archive of the same commit, packs beer-linux-x86_64.tar.gz:
# that archive's files (beer.exe, shader-replace/, licenses, ...), the Linux
# launcher, the launcher's icon and the linux/ scripts.
#
#   bash scripts/build-linux.sh                       # the launcher only
#   bash scripts/build-linux.sh --win64 beer-win64.zip [--out dist]
#
# Needs: Rust (rust-toolchain.toml), Node and pnpm, the Tauri Linux
# libraries (libwebkit2gtk-4.1-dev, libgtk-3-dev, libayatana-appindicator3-dev
# or libappindicator3-dev, librsvg2-dev, libssl-dev, pkg-config, build-essential),
# unzip, tar and sha256sum.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

die() { printf 'build-linux: %s\n' "$*" >&2; exit 1; }

win64=
out=dist
while (($#)); do
    case $1 in
        --win64) shift; win64=${1:-} ;;
        --out) shift; out=${1:-} ;;
        -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
        *) die "Unknown option $1. See --help." ;;
    esac
    shift
done
[[ $(uname -sm) == 'Linux x86_64' ]] || die 'Build on x86-64 Linux.'
for tool in cargo pnpm tar sha256sum; do
    command -v "$tool" >/dev/null || die "Missing $tool."
done
if [[ -n $win64 ]]; then
    [[ -f $win64 ]] || die "No Windows archive at $win64."
    command -v unzip >/dev/null || die 'Missing unzip.'
fi

commit=$(git rev-parse HEAD)
export BEER_BUILD_ID=${BEER_BUILD_ID:-${commit:0:12}-$(date -u +%Y%m%d%H%M%S)}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/launcher/src-tauri/target}
pnpm --dir launcher install --frozen-lockfile
pnpm --dir launcher build
cargo build --release --locked --manifest-path launcher/src-tauri/Cargo.toml
launcher=$CARGO_TARGET_DIR/release/beer-launcher
[[ -f $launcher && -x $launcher ]] || die "Missing $launcher."
hash=$(sha256sum < "$launcher")
printf 'BuildId=%s\nLinuxLauncher=%s\nLinuxLauncherSha256=%s\n' "$BEER_BUILD_ID" "$launcher" "${hash%% *}"
[[ -n $win64 ]] || exit 0

# Stage the Windows archive's files with the Linux launcher in place of the
# Windows one, then pack them in one top folder.
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir -p -- "$stage/beer"
unzip -q -- "$win64" -d "$stage/beer"
[[ -f $stage/beer/beer.exe && -d $stage/beer/shader-replace ]] ||
    die 'The Windows archive has no beer.exe or shader-replace/.'
rm -f -- "$stage/beer/beer-launcher.exe"
install -m 755 -- "$launcher" "$stage/beer/beer-launcher"
install -m 644 -- launcher/src-tauri/icons/icon.png "$stage/beer/icon.png"
mkdir -p -- "$stage/beer/linux"
install -m 755 -- linux/run.sh linux/setup.sh "$stage/beer/linux/"
install -m 644 -- linux/common.sh linux/README.md "$stage/beer/linux/"
mkdir -p -- "$out"
archive=$out/beer-linux-x86_64.tar.gz
tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$archive" beer
sum=$(sha256sum < "$archive")
printf '%s  %s\n' "${sum%% *}" "${archive##*/}" > "$archive.sha256"
printf 'Wrote %s (SHA-256 %s)\n' "$archive" "${sum%% *}"
