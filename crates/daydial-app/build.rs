use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app_privacy.ico");
    println!("cargo:rerun-if-changed=assets/app_idle.ico");

    if !Path::new("app.rc").exists() || !Path::new("assets/app.ico").exists() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_obj = out_dir.join("app_res.o");

    let status = Command::new("windres")
        .args(["app.rc", "-O", "coff", "-o"])
        .arg(&res_obj)
        .status()
        .expect("failed to invoke windres to embed daydial icons and manifest");
    assert!(status.success(), "windres failed");

    println!("cargo:rustc-link-arg-bin=daydial={}", res_obj.display());
}
