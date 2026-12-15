use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_src = manifest_dir.join("assets").join("app.ico");
    if !ico_src.exists() {
        panic!("Missing icon file: {}", ico_src.display());
    }

    // Biên dịch resource trong OUT_DIR (đường dẫn thường không dấu) để tránh lỗi windres với thư mục Unicode.
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let ico_dst = out_dir.join("app.ico");
    fs::copy(&ico_src, &ico_dst).expect("copy app.ico to OUT_DIR");

    let rc_path = out_dir.join("app.rc");
    fs::write(&rc_path, "1 ICON \"app.ico\"\r\n").expect("write app.rc");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        let obj_path = out_dir.join("app_res.o");
        let status = Command::new("windres")
            .current_dir(&out_dir)
            .args(["-O", "coff", "app.rc", "-o", "app_res.o"])
            .status()
            .expect("failed to execute windres");
        assert!(status.success(), "windres exited with {status}");
        println!("cargo:rustc-link-arg-bin=dichgame={}", obj_path.display());
    } else {
        let res_path = out_dir.join("app.res");
        let status = Command::new("rc")
            .current_dir(&out_dir)
            .args(["/nologo", "/fo", "app.res", "app.rc"])
            .status()
            .expect("failed to execute rc");
        assert!(status.success(), "rc exited with {status}");
        println!("cargo:rustc-link-arg-bin=dichgame={}", res_path.display());
    }
}
