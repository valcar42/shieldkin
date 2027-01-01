#!/usr/bin/env bash
# Build the Fellowship SKSE plugin on Linux with clang-cl + xwin. Run on the Linux box.
set -euo pipefail
FVR_HOME="${FVR_HOME:-$HOME/skyrimvr}"
TC="$FVR_HOME/toolchain"
SRC="${SRC:-$FVR_HOME/src/skyrim-vr-multiplayer}"
export PATH="$TC/llvm/bin:$TC/bin:$PATH"
[[ -d "$SRC/.git" ]] || { echo "missing $SRC; push from the Mac first"; exit 1; }
git -C "$SRC" submodule update -q --init --recursive
cd "$SRC/client"
# Use the toolchain's standalone vcpkg clone: vcpkg's baseline lookup runs
# `git --git-dir=<root>/.git`, which breaks when <root> is a submodule (.git is a file).
export VCPKG_ROOT="$TC/vcpkg"
# vcpkg port builds read the template toolchain default XWIN_DIR=$HOME/.xwin
[[ -e "$HOME/.xwin" ]] || ln -s "$TC/xwin-plain" "$HOME/.xwin"
export VCPKG_BINARY_SOURCES=clear
git -C "$VCPKG_ROOT" pull -q --ff-only || true
[[ -x "$VCPKG_ROOT/vcpkg" ]] || "$VCPKG_ROOT/bootstrap-vcpkg.sh" -disableMetrics >/dev/null
cmake --preset release-linux -DXWIN_DIR="$TC/xwin-plain" -DSHIELDKIN_DEV="${SHIELDKIN_DEV:-ON}" ${SK_BUILD_ID:+-DSK_BUILD_ID="$SK_BUILD_ID"} \
  -DCMAKE_TOOLCHAIN_FILE="$VCPKG_ROOT/scripts/buildsystems/vcpkg.cmake"
cmake --build --preset release-linux
dll="$(find build -iname 'ShieldKin.dll' | head -1)"
echo "built: $dll"; file "$dll"
llvm-readobj --coff-exports "$dll" | grep -E 'Name:|Ordinal:'
