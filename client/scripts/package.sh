#!/usr/bin/env bash
# package.sh — build (optional) and create a distributable zip for NexusMods/mod managers.
# Requires bash 4+ (mapfile), GNU grep (-P), and python3.
# Auto-build (without --build-dir) requires Linux (uses release-linux preset).
# Git Bash on Windows is supported with --build-dir pointing at an existing build.
#
# Usage: ./scripts/package.sh [--build-dir <dir>] [--allow-dev] [version]
#   --build-dir  skip cmake build; search <dir> for the DLL instead of build/release-linux
#   --allow-dev  package a SHIELDKIN_DEV=ON build anyway (never for a release: it has the console bridge and the test hooks)
# The archive holds what a mod manager installs under Data/ (r908), and nothing else:
#   SKSE/Plugins/ShieldKin.dll            the plugin (a release build: the script refuses a dev build)
#   SKSE/Plugins/ShieldKin.ini            scripts/ShieldKin.default.ini: [Net] only, no [Dev] / [Test] / [Experimental] line
#   SKSE/Plugins/ShieldKin-LICENSE.txt    the licence (GPL-3.0-or-later)
#   SKSE/Plugins/ShieldKin-NOTICES.txt    the third parties' licences: THIRD_PARTY_NOTICES.md, then each vcpkg library's own copyright file (r1128)
# No image, sound, model or game data. Beside the zip: <zip>.manifest.txt (each file's sha256 and size, the source commit) and <zip>.sha256.
#   version      optional, e.g. 1.0.0 (default: exact git tag or CMakeLists.txt version)

set -euo pipefail

build_dir=""
allow_dev=0
positional=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --build-dir)
            if [[ -z "${2:-}" ]]; then
                echo "Error: --build-dir requires a value"
                exit 1
            fi
            build_dir="$2"; shift 2 ;;
        --allow-dev) allow_dev=1; shift ;;
        --*) echo "Error: unknown option: $1"; exit 1 ;;
        *) positional+=("$1"); shift ;;
    esac
done

if [[ ${#positional[@]} -gt 1 ]]; then
    echo "Error: unexpected arguments: ${positional[*]:1}"
    exit 1
fi

if [[ ! -f "CMakeLists.txt" ]]; then
    echo "Error: must be run from the project root (e.g. ./scripts/package.sh)"
    exit 1
fi

if ! command -v python3 &>/dev/null; then
    echo "Error: python3 is not installed"
    exit 1
fi
for f in scripts/ShieldKin.default.ini LICENSE ../THIRD_PARTY_NOTICES.md; do
    [[ -s "$f" ]] || { echo "Error: $f is missing"; exit 1; }
done
# the settings file ships with the network section only: a dev, test or experimental line is a mistake
if grep -qiE '^\s*\[(Dev|Test|Experimental|Tune|Sim|BRAWL)\]' scripts/ShieldKin.default.ini; then
    echo "Error: scripts/ShieldKin.default.ini has a dev, test or experimental section"
    exit 1
fi

if [[ ${#positional[@]} -gt 0 ]]; then
    version="${positional[0]}"
elif git_tag=$(git describe --tags --exact-match 2>/dev/null); then
    version="${git_tag#v}"
else
    version=$(grep -oP '^\s+VERSION\s+\K[0-9]+\.[0-9]+\.[0-9]+' CMakeLists.txt | head -1 || true)
    if [[ -z "$version" ]]; then
        echo "Error: could not determine version from CMakeLists.txt"
        exit 1
    fi
fi

if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[a-zA-Z0-9.]+)?(\+[a-zA-Z0-9.]+)?$ ]]; then
    echo "Error: invalid version '${version}' — expected X.Y.Z or X.Y.Z-pre or X.Y.Z+build"
    exit 1
fi

if [[ -z "$build_dir" ]]; then
    echo "Building..."
    cmake --preset release-linux
    cmake --build --preset release-linux
    build_dir="build/release-linux"
fi

project_name=$(grep -oP 'PROPERTIES OUTPUT_NAME \K[\w-]+' CMakeLists.txt || true)
if [[ -z "$project_name" ]]; then
    echo "Error: could not determine DLL name from CMakeLists.txt (OUTPUT_NAME not found)"
    exit 1
fi

mapfile -t dlls < <(find "$build_dir" -maxdepth 2 -type f -name "${project_name}.dll")
if [[ ${#dlls[@]} -ne 1 ]]; then
    echo "Error: expected exactly 1 DLL in ${build_dir}, found ${#dlls[@]}"
    exit 1
fi
dll="${dlls[0]}"

# (r908) a release archive holds a release build: the build folder's own record of the switch
cache=$(find "$build_dir" -maxdepth 2 -name CMakeCache.txt | head -1)
dev=$(grep -oP '^SHIELDKIN_DEV:BOOL=\K\w+' "${cache:-/dev/null}" 2>/dev/null || true)
if [[ "$allow_dev" -ne 1 ]]; then
    case "${dev^^}" in
        OFF|0|FALSE|NO) ;;
        "") echo "Error: no SHIELDKIN_DEV in ${build_dir}'s CMakeCache.txt: cannot tell a release build from a dev one (--allow-dev overrides)"; exit 1 ;;
        *) echo "Error: ${build_dir} is a dev build (SHIELDKIN_DEV=${dev}): build with -DSHIELDKIN_DEV=OFF (--allow-dev overrides)"; exit 1 ;;
    esac
fi

name=$(basename "$dll" .dll)
zip_name="dist/${name}-${version}.zip"

mkdir -p dist

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/SKSE/Plugins"
cp "$dll" "$tmp/SKSE/Plugins/"
cp scripts/ShieldKin.default.ini "$tmp/SKSE/Plugins/${name}.ini"
cp LICENSE "$tmp/SKSE/Plugins/${name}-LICENSE.txt"
cp ../THIRD_PARTY_NOTICES.md "$tmp/SKSE/Plugins/${name}-NOTICES.txt"
mapfile -t rights < <(find "$build_dir" -path '*/vcpkg_installed/*/share/*/copyright' -type f | sort)
for f in "${rights[@]}"; do printf '\n### %s (vcpkg)\n\n' "$(basename "$(dirname "$f")")"; cat "$f"; done >> "$tmp/SKSE/Plugins/${name}-NOTICES.txt"
echo "notices: ${#rights[@]} vcpkg libraries' own copyright files added"
# nothing but those four: anything else in the tree is a mistake to stop on
extra=$(cd "$tmp" && find . -type f ! -name "${name}.dll" ! -name "${name}.ini" ! -name "${name}-LICENSE.txt" ! -name "${name}-NOTICES.txt")
[[ -z "$extra" ]] || { echo "Error: unexpected files in the archive tree: $extra"; exit 1; }
[[ ! -e "$zip_name" ]] || { echo "Error: ${zip_name} exists: not overwritten"; exit 1; }
# (r1064) the same last step as the server's archive: refuses anything of the game's, then the zip, its manifest and its sha256
src=$(git rev-parse HEAD 2>/dev/null || echo unknown)
[[ -z "$(git status --porcelain --untracked-files=no 2>/dev/null)" ]] || src="$src with uncommitted changes"
python3 ../tools/install/pack_guard.py pack "$tmp" "$zip_name" --note "source $src" --note "dev build: ${dev:-unknown}"

echo ""
echo "Package: ${zip_name}"

if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    echo "zip=${zip_name}" >> "$GITHUB_OUTPUT"
fi
