#!/usr/bin/env bash
# package_server.sh (r927): assemble what a host unpacks: the server and skcells for Linux and Windows, prepare_data.py with exactly the
# readers it runs, the licence, a start script per platform. No game data and nothing made from it: the host's own prepare_data.py run
# makes that on their machine. Builds nothing, uploads nothing. Writes the folder, <out>.zip, <out>.zip.manifest.txt (each file's
# sha256 and size, the source commit) and <out>.zip.sha256; pack_guard.py refuses to pack anything of the game's (r1064).
# (r1128) Both start scripts pass --new-game, as the gym's leg 00 does (gym.sh): without it the server never starts MQ101 (main.rs `new_game`).
#   tools/install/package_server.sh <out folder, must not exist> --linux <folder with shieldkin-server and skcells> --windows <folder with the .exe files>
#   (cargo build --release --bin shieldkin-server; cargo build --release -p sk-sim --bin skcells; the same with the Windows target)
# Either platform may be left out; the list says which is in.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd); OUT=${1:?out folder}; shift; LIN=; WIN=
while [ $# -gt 0 ]; do case "$1" in --linux) LIN=$2; shift 2;; --windows) WIN=$2; shift 2;; *) echo "unknown: $1" >&2; exit 2;; esac; done
for x in "$OUT" "$OUT.zip" "$OUT.zip.manifest.txt" "$OUT.zip.sha256"; do [ ! -e "$x" ] || { echo "$x exists" >&2; exit 1; }; done
[ -n "$LIN$WIN" ] || { echo "--linux or --windows is needed" >&2; exit 2; }
TMP="$OUT.partial-$$"; mkdir -p "$TMP"; trap 'rm -rf "$TMP"' EXIT
bin() { [ -s "$1" ] || { echo "missing: $1" >&2; exit 1; }; mkdir -p "$TMP/$2"; cp "$1" "$TMP/$2/"; chmod 755 "$TMP/$2/$(basename "$1")"; }
[ -z "$LIN" ] || { bin "$LIN/shieldkin-server" linux; bin "$LIN/skcells" linux; }
[ -z "$WIN" ] || { bin "$WIN/shieldkin-server.exe" windows; bin "$WIN/skcells.exe" windows; }
copy_reader() { mkdir -p "$TMP/$(dirname "$1")"; cp "$ROOT/$1" "$TMP/$1"; }
# the readers: what prepare_data.py runs, and what those import (r1184: condition_functions.py reads the host's own SkyrimVR.exe; its table is not packed)
python3 - "$ROOT" <<'PY' | while read -r f; do copy_reader "$f"; done
import os, re, sys
root = sys.argv[1]
dirs = ["tools/install", "tools/re", "tools/nav", "tools/train", "tools/linux/gym"]
listed = {d: {f for f in os.listdir(os.path.join(root, d))} for d in dirs}   # (exact case: BSA.py is not bsa.py on a Mac)
seen = set()
def add(p):
    if p in seen: return
    seen.add(p); s = open(os.path.join(root, p), encoding="utf-8").read()
    names = {x.split(" as ")[0].strip() for m in re.findall(r"^\s*import +([^#\n]+)", s, re.M) for x in m.split(",")}
    names |= set(re.findall(r"^\s*from +(\w+) +import", s, re.M))
    if p.endswith("prepare_data.py"): names |= set(re.findall(r'"(\w+)\.py"', s))
    for n in names:
        for d in dirs:
            if n + ".py" in listed[d]: add(f"{d}/{n}.py")
add("tools/install/prepare_data.py"); seen.add("tools/install/pylf/sitecustomize.py")
print("\n".join(sorted(seen)))
PY
cp "$ROOT/LICENSE" "$TMP/LICENSE"; cp "$ROOT/THIRD_PARTY_NOTICES.md" "$TMP/THIRD_PARTY_NOTICES.md"
cat > "$TMP/start-server.sh" <<'X'
#!/usr/bin/env bash
# ShieldKin server. The first run makes the server's data from YOUR copy of Skyrim VR (Python 3.9 or newer; about 20 to 40 minutes). Then it starts.
#   ./start-server.sh "<Skyrim VR folder>" [server options]      later: ./start-server.sh [server options]
# The two lines to change:
SERVER_NAME="Shield-Kin server"
PASSWORD=""
# Leave this empty. --near-doors makes smaller data in less time, but characters far from any door then walk through walls and ground.
DATA_OPTION=""
set -euo pipefail
cd "$(dirname "$0")"
if [ ! -d data ]; then
  [ -n "${1:-}" ] || { echo "First run: ./start-server.sh \"<your Skyrim VR folder>\""; exit 1; }
  python3 tools/install/prepare_data.py "$1" data --server linux/shieldkin-server --skcells linux/skcells $DATA_OPTION; shift
elif [ -d "${1:-}" ]; then shift; fi
mkdir -p campaign
# (--new-game: an empty campaign begins at the start of the story; a campaign that has begun goes on where it was)
exec linux/shieldkin-server --data data --campaign campaign --new-game --name "$SERVER_NAME" --password "$PASSWORD" "$@"
X
# (no parentheses round a line that expands the game's folder: "Program Files (x86)" would close them)
sed 's/$/\r/' > "$TMP/start-server.bat" <<'X'
@echo off
rem ShieldKin server. The first run makes the server's data from YOUR copy of Skyrim VR (Python 3.9 or newer; about 20 to 40 minutes). Then it starts.
rem   start-server.bat "<Skyrim VR folder>"      later: start-server.bat
rem The two lines to change:
set "SERVER_NAME=Shield-Kin server"
set "PASSWORD="
rem Leave this empty. --near-doors makes smaller data in less time, but characters far from any door then walk through walls and ground.
set "DATA_OPTION="
set "GAME=%~1"
cd /d "%~dp0"
if exist data\PREPARED.txt goto start
set "PY=python"
where py >nul 2>nul
if not errorlevel 1 set "PY=py -3"
%PY% -c "import sys; sys.exit(sys.version_info < (3, 9))" >nul 2>nul
if errorlevel 1 goto nopython
if not "%GAME%"=="" goto havegame
echo The first run needs your Skyrim VR folder: the one with SkyrimVR.exe in it.
echo In Steam: right-click Skyrim VR, Manage, Browse local files.
set /p "GAME=Paste the folder here and press Enter: "
if "%GAME%"=="" goto nogame
set "GAME=%GAME:"=%"
:havegame
if "%GAME:~-1%"=="\" set "GAME=%GAME:~0,-1%"
%PY% tools\install\prepare_data.py "%GAME%" data --server windows\shieldkin-server.exe --skcells windows\skcells.exe %DATA_OPTION%
if errorlevel 1 goto failed
:start
if not exist campaign mkdir campaign
rem --new-game: an empty campaign begins at the start of the story. A campaign that has begun goes on where it was.
windows\shieldkin-server.exe --data data --campaign campaign --new-game --name "%SERVER_NAME%" --password "%PASSWORD%"
echo The server has stopped.
pause
exit /b
:nopython
echo Python 3.9 or newer was not found. Install it from python.org, tick "Add python.exe to PATH", and run this again.
pause
exit /b 1
:nogame
echo No folder was given.
pause
exit /b 1
:failed
echo The data was not made: the lines above say why.
pause
exit /b 1
X
chmod 755 "$TMP/start-server.sh"
# nothing of the game's, by name, kind and content; then the archive, its manifest and its sha256 (pack_guard.py)
SRC=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown); [ -z "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ] || SRC="$SRC with uncommitted changes"
python3 "$ROOT/tools/install/pack_guard.py" pack "$TMP" "$OUT.zip" --note "source $SRC" --note "Linux programs: $([ -n "$LIN" ] && echo in it || echo NOT in it)" --note "Windows programs: $([ -n "$WIN" ] && echo in it || echo NOT in it)"
mv "$TMP" "$OUT"
[ -n "$LIN" ] || echo "NOT IN IT: Linux"; [ -n "$WIN" ] || echo "NOT IN IT: Windows"
