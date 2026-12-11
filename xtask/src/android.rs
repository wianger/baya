//! `cargo xtask android-build`: cross-compile `mobile-ffi` with cargo-ndk and
//! generate its Kotlin bindings into `apps/android/ffi/generated/`. Gradle
//! never invokes cargo; the `:ffi` module refuses to build until this ran.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::{run, workspace_root};

/// ABIs shipped in the APK: devices and the `x86_64` emulator.
const ABIS: &[(&str, &str)] = &[
    ("arm64-v8a", "aarch64-linux-android"),
    ("x86_64", "x86_64-linux-android"),
];
const MIN_SDK: &str = "33";
const LIBRARY: &str = "libmobile_ffi.so";

pub(crate) fn build(release: bool) -> Result<(), String> {
    let root = workspace_root();
    let generated = root.join("apps/android/ffi/generated");
    let jni_libs = generated.join("jniLibs");
    let kotlin = generated.join("kotlin");
    let assets = generated.join("assets");
    for dir in [&jni_libs, &kotlin, &assets] {
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(|e| format!("cannot clear {}: {e}", dir.display()))?;
        }
    }

    let ndk_home = ndk_home(&root)?;
    let mut ndk = Command::new("cargo");
    ndk.current_dir(&root)
        .env("ANDROID_NDK_HOME", &ndk_home)
        .args(["ndk", "--platform", MIN_SDK]);
    for (abi, _) in ABIS {
        ndk.args(["-t", abi]);
    }
    ndk.args(["build", "--package", "mobile-ffi", "--locked"]);
    if release {
        ndk.arg("--release");
    }
    run(&mut ndk)?;

    // Copy our library only: cargo-ndk's `-o` would also ship every cdylib
    // a dependency declares.
    let profile = if release { "release" } else { "debug" };
    let built = |triple: &str| root.join("target").join(triple).join(profile).join(LIBRARY);
    for (abi, triple) in ABIS {
        let dir = jni_libs.join(abi);
        fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        fs::copy(built(triple), dir.join(LIBRARY))
            .map_err(|e| format!("cannot copy {LIBRARY} for {abi}: {e}"))?;
    }

    let library = built(ABIS[0].1);
    let mut bindgen = Command::new("cargo");
    bindgen
        .current_dir(&root)
        .args([
            "run",
            "--quiet",
            "--locked",
            "--package",
            "xtask",
            "--bin",
            "uniffi-bindgen",
            "--",
        ])
        .args([
            "generate",
            "--language",
            "kotlin",
            "--no-format",
            "--library",
        ])
        .arg(&library)
        .arg("--out-dir")
        .arg(&kotlin);
    run(&mut bindgen)?;

    // The licences of what the library links, for the app's licences screen.
    let triples: Vec<&str> = ABIS.iter().map(|(_, triple)| *triple).collect();
    let (linked, texts) = crate::notices::linked(&root, "mobile-ffi", &triples)?;
    let licenses = assets.join("licenses");
    fs::create_dir_all(&licenses)
        .map_err(|e| format!("cannot create {}: {e}", licenses.display()))?;
    fs::write(
        licenses.join("rust.json"),
        crate::notices::json(&linked, &texts),
    )
    .map_err(|e| format!("cannot write the Rust licences: {e}"))
}

/// The NDK pinned in `.ndk-version`, inside the SDK named by `ANDROID_HOME`
/// (or `ANDROID_SDK_ROOT`). A missing or different NDK is an error, never a
/// fallback to whatever is installed.
fn ndk_home(root: &std::path::Path) -> Result<PathBuf, String> {
    let pinned = fs::read_to_string(root.join(".ndk-version"))
        .map_err(|e| format!("cannot read .ndk-version: {e}"))?;
    let pinned = pinned.trim();
    let sdk = env::var_os("ANDROID_HOME")
        .or_else(|| env::var_os("ANDROID_SDK_ROOT"))
        .ok_or("set ANDROID_HOME to the Android SDK")?;
    let ndk = PathBuf::from(sdk).join("ndk").join(pinned);
    if ndk.join("source.properties").is_file() {
        Ok(ndk)
    } else {
        Err(format!(
            "NDK {pinned} (from .ndk-version) is not installed at {}; install it with `sdkmanager \"ndk;{pinned}\"`",
            ndk.display()
        ))
    }
}
