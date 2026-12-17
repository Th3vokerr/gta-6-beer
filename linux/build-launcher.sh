#!/usr/bin/env bash
# Builds Beer's launcher for Linux on this PC, from the source zip of the
# same release, and puts it in this Beer folder as ./beer-launcher.
# Experimental: tell us how it runs.
#
#   bash linux/build-launcher.sh                      # finds beer-<version>-source.zip
#   bash linux/build-launcher.sh path/to/beer-0.12.0-source.zip
#   bash linux/build-launcher.sh --check              # only says what is missing
#
# The source zip is the one shared with the release (beside beer-win64.zip).
# Nothing is installed system-wide: when a tool or library is missing, the
# script prints the command for your distribution and stops. The build takes
# 5 to 15 minutes the first time and about 2 GB in ~/.cache/beer-build.
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
die() { printf 'build-launcher: %s\n' "$*" >&2; exit 1; }
say() { printf '%s\n' "$*"; }

source_zip=
check_only=0
while (($#)); do
    case $1 in
        --check) check_only=1 ;;
        -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
        -*) die "Unknown option $1. See --help." ;;
        *) source_zip=$1 ;;
    esac
    shift
done

[[ $(uname -sm) == 'Linux x86_64' ]] || die 'This builds the launcher on x86-64 Linux.'
[[ -f $here/beer.exe ]] || die "Run it from the Beer folder (no beer.exe in $here)."

# The release this folder is: the first version in its CHANGELOG.md.
version=$(sed -n 's/^## \([0-9][0-9.]*[0-9]\).*/\1/p' "$here/CHANGELOG.md" 2>/dev/null | head -n 1)
[[ -n $version ]] || die 'No version in CHANGELOG.md: is this a Beer release folder?'

# --- What the build needs ------------------------------------------------
missing_tools=()
for tool in unzip tar sha256sum pkg-config cc; do
    command -v "$tool" >/dev/null || missing_tools+=("$tool")
done
command -v cargo >/dev/null || command -v rustup >/dev/null || missing_tools+=(rustup)
if ! command -v pnpm >/dev/null && ! command -v corepack >/dev/null; then
    missing_tools+=(node)
fi
missing_libs=()
if command -v pkg-config >/dev/null; then
    for lib in webkit2gtk-4.1 gtk+-3.0 librsvg-2.0 openssl; do
        pkg-config --exists "$lib" || missing_libs+=("$lib")
    done
    pkg-config --exists ayatana-appindicator3-0.1 || pkg-config --exists appindicator3-0.1 ||
        missing_libs+=(appindicator)
fi

if ((${#missing_tools[@]} + ${#missing_libs[@]})); then
    say "Missing to build the launcher: ${missing_tools[*]} ${missing_libs[*]}"
    say ''
    id=$( . /etc/os-release 2>/dev/null; printf '%s %s' "${ID:-}" "${ID_LIKE:-}")
    case " $id " in
        *' arch '*|*' manjaro '*|*' endeavouros '*|*' cachyos '*)
            say '  sudo pacman -S --needed base-devel unzip pkgconf webkit2gtk-4.1 gtk3 librsvg openssl libayatana-appindicator nodejs npm rustup'
            ;;
        *' fedora '*|*' rhel '*|*' nobara '*|*' bazzite '*)
            say '  sudo dnf install gcc gcc-c++ make unzip pkgconf-pkg-config webkit2gtk4.1-devel gtk3-devel librsvg2-devel openssl-devel libayatana-appindicator-gtk3-devel nodejs rustup'
            ;;
        *' opensuse'*|*' suse '*)
            say '  sudo zypper install -t pattern devel_basis'
            say '  sudo zypper install unzip pkg-config webkit2gtk3-devel gtk3-devel librsvg-devel libopenssl-devel libayatana-appindicator3-devel nodejs rustup'
            ;;
        *)
            # Debian, Ubuntu, Mint, Pop!_OS and the others built on them.
            say '  sudo apt install build-essential unzip pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libssl-dev libayatana-appindicator3-dev nodejs npm'
            say '  then Rust: https://rustup.rs (curl --proto =https --tlsv1.2 -sSf https://sh.rustup.rs | sh)'
            ;;
    esac
    say ''
    say 'Then run this script again.'
    exit 1
fi
if ((check_only)); then
    say "Everything to build the launcher of Beer $version is here."
    exit 0
fi

# --- The source of this release ------------------------------------------
if [[ -z $source_zip ]]; then
    for dir in "$here" "$here/.." "${XDG_DOWNLOAD_DIR:-$HOME/Downloads}"; do
        if [[ -f $dir/beer-$version-source.zip ]]; then
            source_zip=$dir/beer-$version-source.zip
            break
        fi
    done
fi
[[ -n $source_zip && -f $source_zip ]] ||
    die "Put beer-$version-source.zip (shared with this release) beside the Beer folder, or give its path."
case ${source_zip##*/} in
    "beer-$version-source.zip") ;;
    *) die "${source_zip##*/} is not the source of this Beer ($version): use beer-$version-source.zip." ;;
esac
# Checked against the release's SHA256SUMS.txt when it is beside the zip.
sums=$(dirname -- "$source_zip")/SHA256SUMS.txt
if [[ -f $sums ]]; then
    want=$(awk -v name="beer-$version-source.zip" '{ sub(/\r$/, "") } $2 == name || $2 == "*" name { print $1 }' "$sums")
    have=$(sha256sum < "$source_zip"); have=${have%% *}
    [[ -z $want || ${want,,} == "$have" ]] || die "beer-$version-source.zip does not match SHA256SUMS.txt: download it again."
fi

work=${XDG_CACHE_HOME:-$HOME/.cache}/beer-build/$version
rm -rf -- "$work/src"
mkdir -p -- "$work"
say "Unpacking the source of Beer $version into $work ..."
unzip -q -- "$source_zip" -d "$work/src"
src=$work/src/beer-$version-source
[[ -d $src/launcher/src-tauri ]] || die 'The source zip has no launcher in it.'

# --- Build ---------------------------------------------------------------
pnpm=(pnpm)
if ! command -v pnpm >/dev/null; then
    pnpm=(corepack pnpm)
fi
export COREPACK_ENABLE_AUTO_PIN=0
export BEER_BUILD_ID="$version-linux-$(date -u +%Y%m%d%H%M%S)"
export CARGO_TARGET_DIR=$work/target
say 'Building the launcher (5 to 15 minutes the first time) ...'
"${pnpm[@]}" --dir "$src/launcher" install --frozen-lockfile
"${pnpm[@]}" --dir "$src/launcher" build
# rust-toolchain.toml in the source names the Rust version; rustup fetches it.
(cd -- "$src" && cargo build --release --locked --manifest-path launcher/src-tauri/Cargo.toml)
built=$CARGO_TARGET_DIR/release/beer-launcher
[[ -x $built ]] || die "The build wrote no $built."

# --- Install into this Beer folder ---------------------------------------
install -m 755 -- "$built" "$here/beer-launcher"
install -m 644 -- "$src/launcher/src-tauri/icons/icon.png" "$here/icon.png"
chmod +x -- "$here"/linux/*.sh
rm -rf -- "$work/src"
say ''
say "Done: $here/beer-launcher (Beer $version for Linux, experimental)."
say 'Start it with ./beer-launcher and open Fix: every check there has a one-click button.'
say "To free the build's space: rm -rf $work"
