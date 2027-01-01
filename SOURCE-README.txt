ShieldKin 0.1.6: source
======================

The source of the two archives of release 0.1.6, ShieldKin-0.1.6.zip (the SKSE plugin) and ShieldKin-Server-0.1.6.zip (the server
and the host's data tools). It is a snapshot of commit 0e609993cf83d8ec3a139e2b3d14996d5be7d970.
Licence: GPL-3.0-or-later (LICENSE). Libraries and their licences: THIRD_PARTY_NOTICES.md.

What is where
  client/      the SKSE plugin (C++). client/lib/commonlibsse-ng: CommonLibSSE-NG, commit 12d61f3c39f7d4ba1b1ab543df2bca0e613dc747,
               no file changed; its tests, examples, documents and Flash folders are left out (https://github.com/alandtse/CommonLibSSE-NG)
  net/ core/   the protocol, the transport and small shared headers (C++), used by both programs
  third_party/enet   ENet, unmodified, commit 5a9c537fd464b3c6d3c55e1d3bd47588faf71b42
  server-rs/   the server (Rust): the server, sk-sim (also linked into the plugin) and sk-papyrus. server-rs/data, the *.txt beside sk-sim's
               sources and tools/linux/*.txt, *.json are small tables that are compiled in.
  tools/       the host's data tools as released (tools/install/prepare_data.py starts them) and the packing scripts
  server/ papyrus/ tools/papyrus   an earlier C++ server and a script tool; net/CMakeLists.txt names them

Not in this archive, to be fetched
  Rust crates: from crates.io by cargo, at the versions and checksums of server-rs/Cargo.lock
  vcpkg (spdlog, directxtk, rapidcsv): git clone https://github.com/microsoft/vcpkg, commit 4bc07e3eb00c5a9539a5a7a83415150a9260f8db
  OpenVR (headers and import library): git clone https://github.com/ValveSoftware/openvr client/lib/commonlibsse-ng/extern/openvr,
    then in it: git checkout 60eb187801956ad277f1cae6680e3a410ee0873b
  the Windows SDK and C runtime, for a build on Linux: xwin (cargo install xwin; xwin splat --output <xwin>)

Building (as the release was: on Linux, with clang-cl, lld-link, llvm-lib, llvm-rc, llvm-mt, CMake 3.21+, Ninja, Python 3, cargo and
`rustup target add x86_64-pc-windows-msvc`). Below, <src> is this folder, as an absolute path.
  export SK_BUILD_ID=0.1.6-0e609993c
  # the plugin -> client/build/release-linux/ShieldKin.dll
  printf 'set(PROJECT_VERSION 0.1.6)\nset(PROJECT_VERSION_MAJOR 0)\nset(PROJECT_VERSION_MINOR 1)\nset(PROJECT_VERSION_PATCH 6)\n' > version.cmake
  cd <src>/client
  cmake --preset release-linux -DXWIN_DIR=<xwin> -DSHIELDKIN_DEV=OFF -DSK_BUILD_ID=$SK_BUILD_ID \
    -DCMAKE_TOOLCHAIN_FILE=<vcpkg>/scripts/buildsystems/vcpkg.cmake -DCMAKE_PROJECT_ShieldKin_INCLUDE=<src>/version.cmake
  cmake --build --preset release-linux
  bash scripts/package.sh --build-dir build/release-linux 0.1.6
  # the Linux server
  cmake -S <src>/net -B <src>/build/net -G Ninja -DCMAKE_BUILD_TYPE=Release -DSK_BUILD_ID=$SK_BUILD_ID
  cmake --build <src>/build/net --target sknet_c
  cd <src>/server-rs
  SK_NET_BUILD=<src>/build/net cargo build --release --locked --bin shieldkin-server
  cargo build --release --locked -p sk-sim --bin skcells
  # the Windows server
  cmake -S <src>/net -B <src>/build/net-win -G Ninja -DCMAKE_BUILD_TYPE=Release -DSK_BUILD_ID=$SK_BUILD_ID -DXWIN_DIR=<xwin> \
    -DCMAKE_TOOLCHAIN_FILE=<src>/client/cmake/toolchains/clang-cl-cross.cmake
  cmake --build <src>/build/net-win --target sknet_c
  export SK_NET_BUILD=<src>/build/net-win CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link
  export RUSTFLAGS="-C target-feature=+crt-static -Lnative=<xwin>/crt/lib/x86_64 -Lnative=<xwin>/sdk/lib/um/x86_64 -Lnative=<xwin>/sdk/lib/ucrt/x86_64"
  cargo build --release --locked --target x86_64-pc-windows-msvc --bin shieldkin-server
  cargo build --release --locked --target x86_64-pc-windows-msvc -p sk-sim --bin skcells
  # the server archive: a folder with the two Linux programs, a folder with the two .exe files
  bash <src>/tools/install/package_server.sh <new folder> --linux <folder> --windows <folder>
The release also mapped its build folder's path out of the programs (--remap-path-prefix, -ffile-prefix-map); that changes no code.
The plugin and the server must have the same SK_BUILD_ID, and the same sk-sim sources, Cargo.lock and rustc version (the released
Linux server says rustc 1.99.1): the server refuses others.
tools/linux/build-client.sh is the script the plugin was built with; it expects a git checkout, so use the commands above here.
The test suites are not in this archive: `cargo test` and the plugin's PLUGIN_TESTS_ONLY option do not work from it. No program above needs them.

Differences from the commit (private names and addresses, and tests; no released program's logic)
  server-rs/Cargo.toml: 76 [[test]] rows taken out (the tests are not in this archive)
  server-rs/sk-gym/src/lib.rs: a placeholder in place of an in-house test tool that no released program contains
  server-rs/sk-train/src/lib.rs: a placeholder in place of an in-house test tool that no released program contains
  tools/nav/geometry.py: a development machine's address or folder replaced (as in the released copy)
  tools/train/sites.py: a development machine's address or folder replaced (as in the released copy)
  tools/install/package_server.sh: copy_reader copies (the address it removed is already gone here)
  tools/install/pack_guard.py: the private-text pattern no longer names a person
  tools/linux/build-client.sh: a comment about the development machines taken out
  client/src/Avatars.cpp: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  client/src/PuppetRules.h: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  client/src/Talk.cpp: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  net/include/sk/net/Coop.h: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/sk-papyrus/src/model.rs: 9 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/sk-papyrus/src/scenes.rs: 4 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/sk-papyrus/src/tests.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/sk-papyrus/src/vm.rs: 2 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/bin/shieldkin-papyrus-rs.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/dm.rs: 48 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/gamedata/navmesh.rs: 5 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/gatesides.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/interiors.rs: 2 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/leaver.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/legreplay.rs: 7 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/lib.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/main.rs: 7 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/norun.rs: 6 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/oldworld.rs: 4 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/onewriter.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/partygate.rs: 22 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/passcost.rs: 2 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/pause.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/simhost.rs: 15 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/statepipe.rs: 4 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/story.rs: 15 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/storyact.rs: 2 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/storyactors.rs: 11 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/storylog.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/streamnpcs.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/talk.rs: 9 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/travel.rs: 1 name(s) of a person or a test machine replaced in comments, unit tests or test tools
  server-rs/src/walkbody.rs: 3 name(s) of a person or a test machine replaced in comments, unit tests or test tools

Not in this copy: the in-house test bots, their trained models and the bot test programs (shieldkin-bots, shieldkin-simbot). No released program contains them.
