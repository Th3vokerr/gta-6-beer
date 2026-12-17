#!/usr/bin/env bash
# Shared by run.sh and setup.sh: paths, the runner (Proton through umu-launcher
# or the player's own Wine) and the checks before a start.
# shellcheck shell=bash

die() { printf 'Beer: %s\n' "$*" >&2; exit 1; }

linux_path() {
    local path
    [[ $1 != *$'\r'* && $1 != *$'\n'* ]] || die 'Wine paths cannot contain newlines.'
    # Check trailing newlines in symlink targets before command substitution.
    IFS= read -r -d '' path < <(realpath -mz -- "$1") || return 1
    [[ $path != *:* && $path != *\\* && $path != *$'\n'* && $path != *$'\r'* ]] ||
        die "Wine paths cannot contain colons, backslashes or newlines: $1"
    printf '%s\n' "$path"
}

# Wine maps Z: to the Linux root.
wine_path() {
    printf 'Z:%s\n' "${1//\//\\}"
}

state_path() {
    local path parent
    [[ $1 == /* ]] || die "Use an absolute Linux path for $1"
    path=$(linux_path "$1") || return 1
    [[ $path != / ]] || die 'Use a dedicated directory, not /.'
    parent=$path
    while [[ -n $parent ]]; do
        [[ ! -f $parent/.beer-root ]] || die "Keep saves, prefix and caches outside the source checkout: $path"
        parent=${parent%/*}
    done
    printf '%s\n' "$path"
}

# The folder of beer.exe ($bin), its shader replacements ($shaders) and the
# Microsoft shader compiler beside it ($compiler). BEER_CORE (set by the
# launcher) names beer.exe; otherwise the archive's own, or a source build's.
layout() {
    local target candidate
    root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
    if [[ -n ${BEER_CORE:-} ]]; then
        [[ $BEER_CORE == /* ]] || die 'Use an absolute Linux path for beer.exe.'
        bin=$(dirname -- "$BEER_CORE")
        shaders=$bin/shader-replace
    elif [[ -f $root/beer.exe ]]; then
        bin=$root
        shaders=$root/shader-replace
    else
        target=${CARGO_TARGET_DIR:-target}
        [[ $target == /* ]] || target=$root/$target
        bin=$target/x86_64-pc-windows-msvc/release
        shaders=$root/target/shader-replace
    fi
    bin=$(linux_path "$bin")
    if [[ -n ${BEER_SHADER_REPLACE:-} && ${BEER_SHADER_REPLACE} == /* ]]; then
        shaders=$BEER_SHADER_REPLACE
    fi
    shaders=$(linux_path "$shaders")
    [[ -f $bin/beer.exe && -r $bin/beer.exe ]] ||
        die "Missing $bin/beer.exe. Extract the complete Linux archive into one folder."
    compiler=$bin/d3dcompiler_47.dll
    for candidate in "$bin"/[dD]3[dD][cC][oO][mM][pP][iI][lL][eE][rR]_47.[dD][lL][lL]; do
        [[ -e $candidate || -L $candidate ]] || continue
        [[ ! -e $compiler || $compiler -ef $candidate ]] ||
            die "Multiple copies of d3dcompiler_47.dll in $bin. Use a clean Beer folder."
        compiler=$candidate
    done
    compiler_sha=3e56c1a0867aa04cbca948b3664fcac5d51275865cd044a45a3fd6ce636ee914
}

matches_hash() {
    local digest
    [[ -f $1 && -r $1 ]] || return 1
    digest=$(sha256sum < "$1") || return 1
    [[ ${digest%% *} == "$2" ]]
}

# GE-Proton 11-16 or newer first, compared across every Steam install, then
# Proton Experimental, then an older GE-Proton. PROTONPATH always wins.
find_proton() {
    local steam candidate name major minor best_major=-1 best_minor=-1
    local best='' experimental='' unversioned=''
    if [[ -n ${PROTONPATH:-} ]]; then
        [[ -f $PROTONPATH/proton && -x $PROTONPATH/proton ]] ||
            die "PROTONPATH must name an installed Proton folder containing an executable proton: $PROTONPATH"
        linux_path "$PROTONPATH"
        return
    fi
    for steam in "$HOME/.local/share/Steam" "$HOME/.steam/root" \
        "$HOME/.var/app/com.valvesoftware.Steam/.local/share/Steam" "/usr/share/steam"; do
        for candidate in "$steam"/compatibilitytools.d/GE-Proton*; do
            [[ -f $candidate/proton && -x $candidate/proton ]] || continue
            name=${candidate##*/}
            if [[ $name =~ ^GE-Proton([0-9]+)-([0-9]+)($|[-.]) ]]; then
                major=$((10#${BASH_REMATCH[1]}))
                minor=$((10#${BASH_REMATCH[2]}))
                if ((major > best_major || (major == best_major && minor > best_minor))); then
                    best=$candidate
                    best_major=$major
                    best_minor=$minor
                fi
            elif [[ -z $unversioned ]]; then
                unversioned=$candidate
            fi
        done
        candidate="$steam/steamapps/common/Proton - Experimental"
        if [[ -z $experimental && -f $candidate/proton && -x $candidate/proton ]]; then
            experimental=$candidate
        fi
    done
    if ((best_major > 11 || (best_major == 11 && best_minor >= 16))); then
        linux_path "$best"
    elif [[ -n $experimental ]]; then
        linux_path "$experimental"
    elif [[ -n $best || -n $unversioned ]]; then
        candidate=${best:-$unversioned}
        printf 'Beer: using %s. GE-Proton 11-16 or later, or Proton Experimental, is recommended.\n' "${candidate##*/}" >&2
        linux_path "$candidate"
    else
        die 'Install GE-Proton or Proton Experimental, or set PROTONPATH to its folder.'
    fi
}

# An x86 DLL in the 64-bit search path can have the expected name. Verify
# the DOS header, PE signature, AMD64 machine and PE32+ optional header.
is_x64_pe() {
    local pe
    [[ $(od -An -tx1 -N2 -- "$1" | tr -d '[:space:]') == 4d5a ]] || return 1
    pe=$(od -An -tu4 -j60 -N4 -- "$1" | tr -d '[:space:]') || return 1
    [[ $pe =~ ^[0-9]+$ && $pe -ge 64 ]] || return 1
    [[ $(od -An -tx1 -j"$pe" -N6 -- "$1" | tr -d '[:space:]') == 504500006486 &&
       $(od -An -tx1 -j"$((pe + 24))" -N2 -- "$1" | tr -d '[:space:]') == 0b02 ]]
}

# Plain Wine ships DLLs of these names too. Its builtin marker in the DOS
# stub tells them apart, so an unconfigured prefix fails with a clear message.
check_wine_dll() {
    local dll=$bin/$1.dll
    [[ -f $dll ]] || dll=$WINEPREFIX/drive_c/windows/system32/$1.dll
    if [[ ! -f $dll || ! -s $dll || ! -r $dll ]] || ! is_x64_pe "$dll" 2>/dev/null ||
        dd if="$dll" bs=16 skip=4 count=1 status=none | LC_ALL=C grep -aqFx 'Wine builtin DLL'; then
        die "Missing native $1.dll. Install x64 vkd3d-proton (D3D12) and DXVK (DXGI) in $WINEPREFIX or beside beer.exe."
    fi
}

runner_paths() {
    local base
    [[ ${HOME:-} == /* ]] || die 'Set HOME to an absolute Linux path.'
    [[ ${XDG_DATA_HOME:-} == /* ]] || XDG_DATA_HOME=$HOME/.local/share
    [[ ${XDG_CACHE_HOME:-} == /* ]] || XDG_CACHE_HOME=$HOME/.cache
    base=$XDG_DATA_HOME/beer
    data=$(state_path "${BEER_LINUX_DATA:-${BEER_DATA_DIR:-$base/data}}")
    cache=$(state_path "${BEER_LINUX_CACHE:-${BEER_CACHE_DIR:-$XDG_CACHE_HOME/beer}}")
    runner=${BEER_RUNNER:-proton}
    WINEPREFIX=$(state_path "${WINEPREFIX:-$base/$runner}")
    export WINEPREFIX
    [[ $data/ != "$cache/"* && $cache/ != "$data/"* ]] ||
        die 'Choose separate folders for saves and cache.'
    [[ $WINEPREFIX/ != "$cache/"* && $WINEPREFIX/ != "$data/"* &&
       $cache/ != "$WINEPREFIX/"* && $data/ != "$WINEPREFIX/"* ]] ||
        die 'Keep the Wine prefix separate from saves and cache.'
    case $runner in
        proton)
            [[ -z ${PROTONPATH:-} || $PROTONPATH == /* ]] || die 'Use an absolute Linux path for PROTONPATH.'
            PROTONPATH=$(find_proton)
            export PROTONPATH GAMEID=${GAMEID:-umu-default}
            command_path=$(type -P umu-run) || die 'Install umu-launcher to provide umu-run.'
            ;;
        wine)
            [[ ${WINE:-} != */* || $WINE == /* ]] || die 'Use an absolute Linux path for WINE.'
            [[ ${WINE:-} != *$'\n'* && ${WINE:-} != *$'\r'* ]] || die 'Invalid Wine path.'
            command_path=$(type -P "${WINE:-wine}") || die 'Install Wine or set WINE to its program.'
            [[ -d $WINEPREFIX/drive_c && $WINEPREFIX/dosdevices/z: -ef / ]] ||
                die 'Choose an initialized 64-bit Wine prefix with a Z: mapping to / (WINEPREFIX).'
            check_wine_dll d3d12
            check_wine_dll d3d12core
            check_wine_dll dxgi
            ;;
        *) die 'BEER_RUNNER must be proton or wine.' ;;
    esac
    command_path=$(realpath -s -- "$command_path")
}

preflight() {
    local dxil
    layout
    [[ $(uname -m) == x86_64 ]] || die 'Beer needs x86-64 Linux.'
    if [[ -r /proc/cpuinfo ]] && ! grep -qw avx2 /proc/cpuinfo; then
        die 'Beer needs an x86-64-v3 processor with AVX2.'
    fi
    for dxil in "$shaders"/*.dxil; do
        [[ -f $dxil && -s $dxil ]] || die "Missing or empty compiled shaders in $shaders. Extract the full archive."
    done
    runner_paths
    if ! matches_hash "$compiler" "$compiler_sha"; then
        [[ ! -e $compiler && ! -L $compiler ]] || die "Unexpected compiler at $compiler. Use a clean Beer folder."
        matches_hash "$WINEPREFIX/drive_c/windows/system32/d3dcompiler_47.dll" "$compiler_sha" ||
            matches_hash "$WINEPREFIX/pfx/drive_c/windows/system32/d3dcompiler_47.dll" "$compiler_sha" ||
            die 'Missing the Microsoft shader compiler. Use Install shader compiler in the launcher, or run bash linux/setup.sh --install-compiler.'
    fi
}

# Make folders outside the home folder visible inside the Steam runtime container.
expose_paths() {
    local path
    for path in "$@"; do
        case $path in
            /run/media/*) ;; # Removable game libraries, including Steam Deck microSD
            /|/home/*|/usr/*|/run/*|/tmp/*|/nix/*|/etc/*|/dev/*|/sys/*|/proc/*) continue ;;
        esac
        case ":${PRESSURE_VESSEL_FILESYSTEMS_RW:-}:" in *":$path:"*) continue ;; esac
        export PRESSURE_VESSEL_FILESYSTEMS_RW="${PRESSURE_VESSEL_FILESYSTEMS_RW:+$PRESSURE_VESSEL_FILESYSTEMS_RW:}$path"
    done
}
