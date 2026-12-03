use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(status) = Command::new("rc.exe").arg("/?").output() {
        if status.status.success() || !status.stdout.is_empty() || !status.stderr.is_empty() {
            return Some(PathBuf::from("rc.exe"));
        }
    }
    let kits_root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut best: Option<PathBuf> = None;
    if let Ok(entries) = std::fs::read_dir(kits_root) {
        let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        versions.sort();
        for v in versions.into_iter().rev() {
            let candidate = v.join("x64").join("rc.exe");
            if candidate.exists() {
                best = Some(candidate);
                break;
            }
        }
    }
    best
}

fn main() {
    println!("cargo:rerun-if-changed=assets/lumadesk.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; skipping icon resource embedding");
        return;
    };

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = manifest_dir.join("assets").join("app.rc");
    let res_path = out_dir.join("lumadesk_app.res");

    let status = Command::new(&rc_exe)
        .current_dir(manifest_dir.join("assets"))
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status();

    match status {
        Ok(s) if s.success() && res_path.exists() => {
            println!("cargo:rustc-link-arg-bin=lumadesk-host={}", res_path.display());
        }
        other => {
            println!("cargo:warning=rc.exe failed ({other:?}); skipping icon embedding");
        }
    }
}
