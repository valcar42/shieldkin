cmake_minimum_required(VERSION 3.21)

project(
    ShieldKin
    VERSION 0.0.1
    DESCRIPTION "An SKSE plugin for Skyrim SE/AE"
    LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

option(PLUGIN_TESTS_ONLY "Build unit tests instead of the plugin" OFF)

if(PLUGIN_TESTS_ONLY)

    find_package(Catch2 3 CONFIG REQUIRED)

    include(CTest)
    include(Catch)

    add_executable(${PROJECT_NAME}Tests test/ExampleTests.cpp test/BrawlTests.cpp test/TalkWireTests.cpp)

    target_include_directories(${PROJECT_NAME}Tests PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/src")

    target_link_libraries(${PROJECT_NAME}Tests PRIVATE Catch2::Catch2WithMain)

    catch_discover_tests(${PROJECT_NAME}Tests)

else()

    # Fail fast with an actionable message if the submodule wasn't checked out.
    if(NOT EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/lib/commonlibsse-ng/CMakeLists.txt")
        message(FATAL_ERROR "lib/commonlibsse-ng is not checked out. Clone with --recurse-submodules, "
                            "or run: git submodule update --init --recursive")
    endif()

    # Dev tools (console bridge, AutoCOC, in-game voice notes). OFF by default so a release build
    # can never ship them; tools/linux/build-client.sh turns it on for the dev box.
    option(SHIELDKIN_DEV "Build dev-only tools into the plugin (never for releases)" OFF)

    # (r1128) A release build does not name the build machine's home folder: the 21 Dec DLL held it 457 times (__FILE__, source_location,
    # Rust's panic locations, the PDB's path). Paths under $HOME read /build/... instead. Flags only: no code changes, the strings and the
    # hash of the DLL do. The dev build is left exactly as it was. pack_guard.py refuses a program that still names a home folder.
    set(SK_RUST_REMAP "")
    if(NOT SHIELDKIN_DEV AND CMAKE_CXX_COMPILER_ID STREQUAL "Clang" AND DEFINED ENV{HOME})
        add_compile_options("$<$<COMPILE_LANGUAGE:C,CXX>:/clang:-ffile-prefix-map=$ENV{HOME}=/build>")
        add_link_options("/PDBALTPATH:%_PDB%")
        set(SK_RUST_REMAP " --remap-path-prefix=$ENV{HOME}=/build")
    endif()

    # Dependencies

    find_package(spdlog CONFIG REQUIRED)
    # directxtk must be found before add_commonlibsse_plugin (CommonLibSSE-NG links
    # Microsoft::DirectXTK transitively).
    find_package(directxtk CONFIG REQUIRED)
    # rapidcsv must be in vcpkg.json (CommonLibSSE-NG unconditionally adds it as an include dir)

    # CommonLibSSE-NG

    set(ENABLE_SKYRIM_SE
        ON
        CACHE BOOL "" FORCE)
    set(ENABLE_SKYRIM_AE
        ON
        CACHE BOOL "" FORCE)
    set(ENABLE_SKYRIM_VR
        ON
        CACHE BOOL "" FORCE)
    set(BUILD_TESTS
        OFF
        CACHE BOOL "" FORCE)
    set(SKSE_SUPPORT_XBYAK
        OFF
        CACHE BOOL "" FORCE)

    # Players often have an old msvcp140.dll (e.g. 14.0.24215 from 2016, installed by Skyrim VR's
    # Steam install script). The constexpr std::mutex constructor in newer STL headers null-derefs
    # inside those runtimes; this documented flag keeps the old ABI. Applies to CommonLib too.
    add_compile_definitions(_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR)

    # With SE, AE, and VR all enabled, Prebuilt.cmake fetches a prebuilt CommonLibSSE.lib on
    # GITHUB_ACTIONS. That artifact is MSVC-only and cannot link with the clang-cl cross toolchain.
    # COMMONLIB_PREBUILT=OFF does not stop the fetch, so the env var is unset for this call only.
    set(_github_actions "$ENV{GITHUB_ACTIONS}")
    unset(ENV{GITHUB_ACTIONS})
    add_subdirectory("${CMAKE_CURRENT_SOURCE_DIR}/lib/commonlibsse-ng" "${CMAKE_CURRENT_BINARY_DIR}/commonlibsse-ng"
                     EXCLUDE_FROM_ALL)
    set(ENV{GITHUB_ACTIONS} "${_github_actions}")

    include("${CMAKE_CURRENT_SOURCE_DIR}/lib/commonlibsse-ng/cmake/CommonLibSSE.cmake")

    file(MAKE_DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}/src")
    configure_file("${CMAKE_CURRENT_SOURCE_DIR}/cmake/version.rc.in" "${CMAKE_CURRENT_BINARY_DIR}/src/version.rc" @ONLY)

    # Plugin — auto-generates SKSEPlugin_Version; Plugin.cpp only needs SKSEPlugin_Load
    add_commonlibsse_plugin(
        ${PROJECT_NAME}
        NAME
        "ShieldKin"
        AUTHOR
        "Shield-Kin contributors"
        SOURCES
        src/Plugin.cpp
        src/Net.cpp
        src/NewRun.cpp
        src/Clock.cpp
        src/Travel.cpp
        src/Avatars.cpp
        src/Npcs.cpp
        src/Hands.cpp
        src/Frame.cpp
        src/Locomotion.cpp
        src/Battle.cpp
        src/Pointer.cpp
        src/SafeMove.cpp
        src/Spawns.cpp
        src/Unresolved.cpp
        src/Harm.cpp
        src/NameGuard.cpp
        src/PathGuard.cpp
        src/MoveDiagGuard.cpp
        src/RoomAttachGuard.cpp
        src/LightGuard.cpp
        src/Gestures.cpp
        src/Story.cpp
        src/Quests.cpp
        src/Vote.cpp
        src/Eyes.cpp
        src/Gym.cpp
        src/Senses.cpp
        src/Trace.cpp
        src/Appearance.cpp
        src/Party.cpp
        src/Coop.cpp
        src/Grudges.cpp
        src/Arbitration.cpp
        src/Talk.cpp
        src/MenuHands.cpp
        src/Menus.cpp
        src/Loot.cpp
        src/DeathRelay.cpp
        src/Corpses.cpp
        src/LeveledPick.cpp
        src/StatePipe.cpp
        src/Doors.cpp
        src/Dm.cpp
        src/Errands.cpp
        src/Loadouts.cpp
        src/Grants.cpp
        src/Gifts.cpp
        src/QuestCarry.cpp
        src/Watchdog.cpp
        src/CombatFx.cpp
        src/Attack.cpp
        src/Drive.cpp
        src/Fight.cpp
        src/Brawl.cpp
        src/BrawlBodies.cpp
        src/KnockProbe.cpp
        src/StealAlarm.cpp
        src/TrespassAlarm.cpp
        src/EngineBarks.cpp
        src/Pickpocket.cpp
        src/BrawlFeel.cpp
        src/Sim.cpp
        src/SimCells.cpp
        "${CMAKE_CURRENT_BINARY_DIR}/src/version.rc"
        USE_ADDRESS_LIBRARY)

    source_group("Resources" FILES "${CMAKE_CURRENT_BINARY_DIR}/src/version.rc")

    # cmake_llvm_rc preprocesses RC files using the target's INCLUDE_DIRECTORIES, not CMAKE_C_FLAGS.
    # The xwin SDK paths are in CMAKE_C_FLAGS_INIT as /imsvc flags and are invisible to cmake_llvm_rc,
    # so we add them explicitly here for the RC compiler to find winres.h.
    if(DEFINED XWIN_DIR)
        target_include_directories(
            ${PROJECT_NAME} SYSTEM PRIVATE "$<$<COMPILE_LANGUAGE:RC>:${XWIN_DIR}/sdk/include/um>"
                                           "$<$<COMPILE_LANGUAGE:RC>:${XWIN_DIR}/sdk/include/shared>")
    endif()

    target_precompile_headers(${PROJECT_NAME} PRIVATE src/PCH.h)

    # (the SHIELDKIN_DEV option is declared at the top: the release build's path flags need it before CommonLib is added)
    target_compile_definitions(${PROJECT_NAME} PRIVATE SHIELDKIN_DEV=$<BOOL:${SHIELDKIN_DEV}>)

    # Shield-Kin net core (ENet + transport), built without the plugin PCH so winsock2.h
    # never collides with the Windows headers CommonLib pulls in.
    set(SK_NET_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../net")
    set(SK_ENET_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../third_party/enet")
    enable_language(C)  # ENet is C; the template project() only enables CXX
    file(GLOB SK_ENET_SOURCES "${SK_ENET_DIR}/*.c")
    add_library(sk_enet STATIC ${SK_ENET_SOURCES})
    target_include_directories(sk_enet PUBLIC "${SK_ENET_DIR}/include")
    target_compile_definitions(sk_enet PRIVATE _WINSOCK_DEPRECATED_NO_WARNINGS)
    target_link_libraries(sk_enet PUBLIC ws2_32 winmm)
    add_library(sk_net STATIC "${SK_NET_DIR}/src/Transport.cpp" "${SK_NET_DIR}/src/Join.cpp")
    target_include_directories(sk_net PUBLIC "${SK_NET_DIR}/include")
    target_compile_features(sk_net PUBLIC cxx_std_23)
    target_link_libraries(sk_net PUBLIC sk_enet)
    set(SK_BUILD_ID "dev" CACHE STRING "Exact build id shared by client and server")
    target_compile_definitions(sk_net PUBLIC SK_BUILD_ID="${SK_BUILD_ID}")
    target_link_libraries(${PROJECT_NAME} PRIVATE sk_net)

    # The deterministic sim (server-rs/sk-sim): the same Rust crate the server runs, built here as a static library for
    # x86_64-pc-windows-msvc with the static CRT (this plugin is /MT) and linked through its C ABI (src/sim/sk_sim.h) for
    # local prediction (docs/design/replication.md section 1e). Needs cargo and `rustup target add x86_64-pc-windows-msvc`.
    find_program(SK_CARGO cargo HINTS "$ENV{HOME}/.cargo/bin" REQUIRED)
    set(SK_SIM_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../server-rs")
    set(SK_SIM_TARGET_DIR "${CMAKE_CURRENT_BINARY_DIR}/sk-sim")
    set(SK_SIM_LIB "${SK_SIM_TARGET_DIR}/x86_64-pc-windows-msvc/release/sk_sim.lib")
    file(GLOB_RECURSE SK_SIM_SOURCES CONFIGURE_DEPENDS "${SK_SIM_DIR}/sk-sim/src/*.rs")
    add_custom_command(
        OUTPUT "${SK_SIM_LIB}"
        COMMAND ${CMAKE_COMMAND} -E env "RUSTFLAGS=-Ctarget-feature=+crt-static${SK_RUST_REMAP}" "CARGO_TARGET_DIR=${SK_SIM_TARGET_DIR}"
                "${SK_CARGO}" build --release --locked -p sk-sim --lib --target x86_64-pc-windows-msvc
        WORKING_DIRECTORY "${SK_SIM_DIR}"
        DEPENDS ${SK_SIM_SOURCES} "${SK_SIM_DIR}/sk-sim/Cargo.toml" "${SK_SIM_DIR}/sk-sim/build.rs" "${SK_SIM_DIR}/Cargo.lock"
        COMMENT "sk-sim for x86_64-pc-windows-msvc (static CRT)"
        VERBATIM)
    add_custom_target(sk_sim_lib DEPENDS "${SK_SIM_LIB}")
    add_dependencies(${PROJECT_NAME} sk_sim_lib)
    target_link_libraries(${PROJECT_NAME} PRIVATE "${SK_SIM_LIB}" ntdll userenv ws2_32 bcrypt advapi32 kernel32)

    target_include_directories(${PROJECT_NAME} PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../core/include")
    target_include_directories(${PROJECT_NAME} PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/src"
                                                       "${CMAKE_CURRENT_BINARY_DIR}/src")

    set_target_properties(
        ${PROJECT_NAME}
        PROPERTIES OUTPUT_NAME ShieldKin
                   PREFIX ""
                   SUFFIX ".dll")

    # Compiler/linker flags: /Zi emits PDB in all configs; Release gets full optimization + /DEBUG:FULL
    if(MSVC)
        target_compile_options(${PROJECT_NAME} PRIVATE /Zi "$<$<CONFIG:Release>:/Zc:inline;/JMC->")
        target_link_options(${PROJECT_NAME} PRIVATE "$<$<CONFIG:Debug>:/INCREMENTAL;/OPT:NOREF;/OPT:NOICF>"
                            "$<$<CONFIG:Release>:/INCREMENTAL:NO;/OPT:REF;/OPT:ICF;/DEBUG:FULL>")
    endif()

    # LTO/IPO — guarded: unconditionally setting IPO causes a fatal error on toolchains that don't support it
    include(CheckIPOSupported)
    check_ipo_supported(RESULT _ipo_supported OUTPUT _ipo_output)
    if(_ipo_supported)
        set_target_properties(${PROJECT_NAME} PROPERTIES INTERPROCEDURAL_OPTIMIZATION_RELEASE TRUE)
    else()
        message(VERBOSE "IPO not supported: ${_ipo_output}")
    endif()

    # Deploy: copies DLL + PDB to SKYRIM_MODS_FOLDER, SKYRIM_FOLDER/Data, or build/deploy/ as fallback

    if(DEFINED ENV{SKYRIM_MODS_FOLDER} AND IS_DIRECTORY "$ENV{SKYRIM_MODS_FOLDER}")
        set(_default_deploy "$ENV{SKYRIM_MODS_FOLDER}/${PROJECT_NAME}")
    elseif(DEFINED ENV{SKYRIM_FOLDER} AND IS_DIRECTORY "$ENV{SKYRIM_FOLDER}/Data")
        set(_default_deploy "$ENV{SKYRIM_FOLDER}/Data")
    else()
        set(_default_deploy "${CMAKE_BINARY_DIR}/deploy/${PROJECT_NAME}")
    endif()

    set(DEPLOY_DIR_OVERRIDE
        ""
        CACHE
            PATH
            "Override deploy destination (leave empty to derive from SKYRIM_MODS_FOLDER or SKYRIM_FOLDER in the environment, optionally sourced from .env)"
    )

    # DEPLOY_DIR was previously written to the cache by the project and is no longer supported.
    # Clear it so stale cached values don't shadow the env-derived path. Users who want a
    # fixed deploy path should use -DDEPLOY_DIR_OVERRIDE=... instead.
    if(DEFINED CACHE{DEPLOY_DIR})
        message(WARNING "DEPLOY_DIR is no longer a cache variable and has been removed. "
                        "To pin a fixed deploy path, set -DDEPLOY_DIR_OVERRIDE=... instead.")
        unset(DEPLOY_DIR CACHE)
    endif()

    # Always recompute so environment changes take effect on every configure.
    # DEPLOY_DIR_OVERRIDE (if set) wins over the env-derived default.
    unset(DEPLOY_DIR CACHE)
    if(NOT DEPLOY_DIR_OVERRIDE STREQUAL "")
        set(DEPLOY_DIR "${DEPLOY_DIR_OVERRIDE}")
    else()
        set(DEPLOY_DIR "${_default_deploy}")
    endif()

    install(TARGETS ${PROJECT_NAME} RUNTIME DESTINATION "${DEPLOY_DIR}/SKSE/Plugins")

    install(
        FILES "$<TARGET_PDB_FILE:${PROJECT_NAME}>"
        DESTINATION "${DEPLOY_DIR}/SKSE/Plugins"
        OPTIONAL)

    # `cmake --build --preset deploy`  (or  cmake --workflow --preset deploy)
    add_custom_target(
        deploy
        COMMAND "${CMAKE_COMMAND}" --install "${CMAKE_BINARY_DIR}"
        DEPENDS ${PROJECT_NAME}
        COMMENT "Deploying to ${DEPLOY_DIR}/SKSE/Plugins")

endif() # PLUGIN_TESTS_ONLY
