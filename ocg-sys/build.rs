use std::path::PathBuf;

const LUA_SRC: &[&str] = &[
    "lapi", "lauxlib", "lbaselib", "lcode", "lctype", "ldebug", "ldo", "ldump", "lfunc", "lgc",
    "liolib", "llex", "lmathlib", "lmem", "lobject", "lopcodes", "lparser", "lstate", "lstring",
    "lstrlib", "ltable", "ltablib", "ltm", "lundump", "lvm", "lzio",
];

const CORE_SRC: &[&str] = &[
    "card",
    "duel",
    "effect",
    "field",
    "interpreter",
    "libcard",
    "libdebug",
    "libduel",
    "libeffect",
    "libgroup",
    "ocgapi",
    "operations",
    "playerop",
    "processor",
    "processor_visit",
    "scriptlib",
];

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let core = manifest
        .join("../vendor/ygopro-core")
        .canonicalize()
        .expect("vendor/ygopro-core missing; run `git submodule update --init --recursive`");
    let lua = core.join("lua");
    let lua_src = lua.join("src");

    // Lua is built as C++ with luaconf-customize.h prepended (see lua/meson.build).
    let mut lua_build = cc::Build::new();
    lua_build
        .cpp(true)
        .warnings(false)
        .include(&lua_src)
        .flag("-x")
        .flag("c++")
        .flag("-include")
        .flag(lua.join("luaconf-customize.h").to_str().unwrap());
    for f in LUA_SRC {
        lua_build.file(lua_src.join(format!("{f}.c")));
    }
    lua_build.compile("ygolua");

    let mut core_build = cc::Build::new();
    core_build
        .cpp(true)
        .std("c++17")
        .flag("-fno-rtti")
        .include(&core)
        .include(&lua_src);
    for f in CORE_SRC {
        core_build.file(core.join(format!("{f}.cpp")));
    }
    core_build.compile("ocgcore");

    println!("cargo:rustc-link-lib=stdc++");

    if std::env::var_os("LIBCLANG_PATH").is_none() {
        let p = "/usr/lib/x86_64-linux-gnu";
        if std::path::Path::new(p).join("libclang-18.so.1").exists() {
            std::env::set_var("LIBCLANG_PATH", p);
        }
    }

    let bindings = bindgen::Builder::default()
        .header(manifest.join("wrapper.h").to_str().unwrap())
        .clang_arg(format!("-I{}", core.display()))
        .allowlist_function("OCG_.*")
        .allowlist_type("OCG_.*")
        .allowlist_var("(MSG|DUEL|LOCATION|POS|TYPE|QUERY)_.*")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("bindgen failed");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    bindings.write_to_file(out.join("bindings.rs")).unwrap();

    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=build.rs");
    // Rebuild the engine when the submodule moves.
    println!("cargo:rerun-if-changed=../vendor/ygopro-core");
    println!("cargo:rerun-if-env-changed=LIBCLANG_PATH");
}
