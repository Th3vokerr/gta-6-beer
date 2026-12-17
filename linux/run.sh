#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=linux/common.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

mode=play
prepare_mode=
print_env=0
game=
game_dir=
while (($#)); do
    case $1 in
        --dry-run|--config|--prepare|--prepare-shaders|--translate|--launcher)
            [[ $mode == play ]] || die 'Choose only one of --dry-run, --config, --prepare or --launcher.'
            mode=${1#--}
            if [[ $mode == prepare ]]; then
                shift
                case ${1:-} in
                    full|balanced|fast) prepare_mode=$1 ;;
                    *) die '--prepare requires full, balanced or fast.' ;;
                esac
            fi ;;
        --print-env) print_env=1 ;;
        -h|--help)
            echo 'Usage: bash linux/run.sh [--print-env] [--dry-run] GAME_EXE_OR_DIR [-- beer run options...]'
            echo '       bash linux/run.sh [--print-env] --prepare full|balanced|fast GAME_EXE_OR_DIR'
            echo '       bash linux/run.sh [--print-env] --config'
            echo '       bash linux/run.sh [--print-env] --prepare-shaders|--translate GAME_DIR [-- options...]'
            echo 'Preparation scans the game folder without starting gameplay.'
            echo 'Only --print-env skips Wine/Proton. --dry-run loads the title and stops after import binding.'
            echo 'The launcher uses --launcher -- BEER_ARGS...: the arguments of beer.exe as on Windows,'
            echo 'with absolute Linux paths, which are given to beer.exe as Windows paths.'
            exit 0 ;;
        --)
            [[ $mode != prepare ]] || die '--prepare takes no additional arguments.'
            shift; break ;;
        -*) die "Unknown option $1. Put beer run options after --." ;;
        *) [[ -z $game ]] || die 'Pass one game path.'; game=$1 ;;
    esac
    shift
done

extra_paths=()
if [[ $mode == launcher ]]; then
    [[ -z $game ]] || die '--launcher takes the arguments of beer.exe after --.'
    # The launcher's arguments, as on Windows: an absolute Linux path becomes
    # a Windows path. Nothing else in them starts with a slash.
    args=()
    for arg in "$@"; do
        if [[ $arg == /* ]]; then
            path=$(linux_path "$arg")
            extra_paths+=("$(dirname -- "$path")")
            args+=("$(wine_path "$path")")
        else
            args+=("$arg")
        fi
    done
elif [[ $mode == config ]]; then
    [[ -z $game && $# == 0 ]] || die '--config takes no game path or additional arguments.'
    args=(config)
else
    game=${game:-${BEER_GAME_EXE:-}}
    [[ -n $game ]] || die 'Pass the game executable or folder, or set BEER_GAME_EXE.'
    [[ $game != *$'\r'* && $game != *$'\n'* ]] || die 'Invalid game path.'
    if [[ $mode == prepare-shaders || $mode == translate ]]; then
        [[ $game == /* ]] || die 'Use an absolute Linux path for the game.'
    fi
    if [[ -d $game ]]; then
        [[ -f $game/game_scarlett_master.exe ]] || game=$game/game
        game=$game/game_scarlett_master.exe
    fi
    [[ -f $game && -r $game ]] || die "Game executable missing or unreadable: $game"
    [[ ${game,,} == *.exe ]] || die 'Choose the game executable (.exe) or its folder.'
    game=$(linux_path "$game")
    game_dir=$(dirname -- "$game")
    export BEER_GAME_DIR
    BEER_GAME_DIR=$(wine_path "$game_dir")
    if [[ $mode == prepare-shaders || $mode == translate ]]; then
        args=("$mode" "$BEER_GAME_DIR" "$@")
    elif [[ $mode == prepare ]]; then
        args=(prepare-shaders "$(wine_path "$game_dir")" --prepare-mode "$prepare_mode")
    else
        # Only the wrapper decides whether the title runs. The second
        # separator belongs to beer.exe; what follows it goes to the title.
        for arg in "$@"; do
            [[ $arg != -- ]] || break
            [[ $arg != --execute && $arg != --execute=* ]] || die 'Do not pass --execute. Leave out --dry-run to play.'
        done
        args=(run "$(wine_path "$game")")
        if [[ $mode == play ]]; then args+=(--execute); fi
        args+=("$@")
    fi
fi

preflight
export BEER_DATA_DIR BEER_CACHE_DIR BEER_SHADER_REPLACE
BEER_DATA_DIR=$(wine_path "$data")
BEER_CACHE_DIR=$(wine_path "$cache")
BEER_SHADER_REPLACE=$(wine_path "$shaders")
# Some Proton builds lose the Windows process's console output: keep the same
# log in a file too. An explicitly empty BEER_LOG_FILE turns it off.
if [[ $runner == proton ]]; then
    export BEER_LOG_FILE=${BEER_LOG_FILE-"$cache/last-run.log"}
fi
# Check before linux_path resolves links. A log must not truncate an
# unrelated file through a link, or block the start on a pipe.
if [[ ${BEER_LOG_FILE:-} == /* && ( -L $BEER_LOG_FILE || ( -e $BEER_LOG_FILE && ! -f $BEER_LOG_FILE ) ) ]]; then
    printf 'Beer: skipping a log that is not a plain file: %s\n' "$BEER_LOG_FILE" >&2
    export BEER_LOG_FILE=
fi
if ((!print_env)) && [[ -n ${BEER_LOG_FILE:-} ]]; then
    printf 'Beer log: %s\n' "$BEER_LOG_FILE" >&2
fi
# The script's own settings are not beer.exe's: they would only change the
# pipeline cache's keys.
unset BEER_CORE BEER_RUNNER BEER_LINUX_DATA BEER_LINUX_CACHE BEER_GAME_EXE
# Every other BEER_ variable holding an absolute Linux path (runtime folders,
# bindings, the log, the game folder from the launcher) is given to beer.exe
# as a Windows path. Windows paths are kept as they are.
while IFS= read -r key; do
    [[ $key == BEER_* ]] || continue
    value=${!key:-}
    [[ $value == /* ]] || continue
    [[ $value != *$'\n'* && $value != *$'\r'* ]] || die "Invalid path for $key"
    path=$(linux_path "$value")
    if [[ -d $path ]]; then
        extra_paths+=("$path")
    else
        extra_paths+=("$(dirname -- "$path")")
    fi
    export "$key=$(wine_path "$path")"
done < <(compgen -e)
export VKD3D_CONFIG=${VKD3D_CONFIG-pipeline_library_app_cache}
# NVIDIA: DLSS, Reflex and frame generation need NVAPI, which Proton only
# offers when asked.
if [[ -r /proc/driver/nvidia/version ]]; then
    export PROTON_ENABLE_NVAPI=${PROTON_ENABLE_NVAPI-1} PROTON_FORCE_NVAPI=${PROTON_FORCE_NVAPI-1}
    export DXVK_ENABLE_NVAPI=${DXVK_ENABLE_NVAPI-1}
fi
if [[ $runner == proton ]]; then
    export STEAM_COMPAT_INSTALL_PATH=${STEAM_COMPAT_INSTALL_PATH:-$bin}
    expose_paths "$bin" "$shaders" "$data" "$cache" "$WINEPREFIX" "${extra_paths[@]}"
    if [[ -n $game_dir ]]; then expose_paths "$game_dir"; fi
else
    export WINEDLLOVERRIDES="${WINEDLLOVERRIDES:+$WINEDLLOVERRIDES;}d3d12,d3d12core,dxgi=n"
fi
export WINEDLLOVERRIDES="${WINEDLLOVERRIDES:+$WINEDLLOVERRIDES;}d3dcompiler_47=n"
# A Windows path for beer.exe: given a Linux path, GE-Proton routes a
# console program through a window shim that loses its output and exit code.
cmd=("$command_path" "$(wine_path "$bin/beer.exe")" "${args[@]}")
if ((print_env)); then
    printf 'Runner=%s\nWINEPREFIX=%s\nBEER_DATA_DIR=%s\nBEER_CACHE_DIR=%s\nBEER_SHADER_REPLACE=%s\n' \
        "$runner" "$WINEPREFIX" "$BEER_DATA_DIR" "$BEER_CACHE_DIR" "$BEER_SHADER_REPLACE"
    if [[ $runner == proton ]]; then printf 'PROTONPATH=%s\n' "$PROTONPATH"; fi
    if [[ -n ${BEER_LOG_FILE:-} ]]; then printf 'BEER_LOG_FILE=%s\n' "$BEER_LOG_FILE"; fi
    printf '%q ' "${cmd[@]}"
    printf '\n'
    exit 0
fi
mkdir -p -- "$data" "$cache" "$WINEPREFIX"
# The launcher starts beer.exe in its own folder, as on Windows.
if [[ $mode == launcher ]]; then cd -- "$bin"; else cd -- "$data"; fi
exec "${cmd[@]}"
