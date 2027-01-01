// Links the C++ protocol + transport (net/c/sknet_c.*, built by CMake into build/net) so the Rust
// server uses exactly the same message codec and ENet as the game client.
use std::path::PathBuf;

fn main() {
    let dir = std::env::var("SK_NET_BUILD").map(PathBuf::from).unwrap_or_else(|_| {
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../build/net")
    });
    // (r908) the TARGET's system, not the host's: a build script's own cfg! is the machine that compiles (the Windows server is
    // cross-built on Linux, docs/design/install-path.md). MSVC names a static library <name>.lib and needs no C++ runtime named.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc");
    for lib in ["sknet_c", "sknet", "enet"] {
        let file = dir.join(if msvc { format!("{lib}.lib") } else { format!("lib{lib}.a") });
        if !file.exists() {
            panic!("{} missing: build the C++ side first (cmake --build build/net --target sknet_c)", file.display());
        }
        println!("cargo:rerun-if-changed={}", file.display());
    }
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=sknet_c");
    println!("cargo:rustc-link-lib=static=sknet");
    println!("cargo:rustc-link-lib=static=enet");
    if target_os == "windows" {
        // ENet's sockets and timer (net/CMakeLists.txt links the same two)
        println!("cargo:rustc-link-lib=dylib=ws2_32");
        println!("cargo:rustc-link-lib=dylib=winmm");
    }
    if !msvc {
        let cxx = if target_os == "macos" { "c++" } else { "stdc++" };
        println!("cargo:rustc-link-lib=dylib={cxx}");
    }
    println!("cargo:rerun-if-env-changed=SK_NET_BUILD");
}
