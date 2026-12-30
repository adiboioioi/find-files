use std::env;
use std::io;
use std::path::PathBuf;
use std::process::Command;

fn main() -> io::Result<()> {
    for path in [
        "assets/windows.rc",
        "assets/app.manifest",
        "assets/find-files.ico",
        "assets/third-party-notices.txt",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let output =
        PathBuf::from(env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("Missing OUT_DIR"))?)
            .join("find-files.res");
    let result = Command::new("rc.exe")
        .args(["/nologo", "/fo"])
        .arg(&output)
        .arg("assets/windows.rc")
        .status()?;
    if !result.success() {
        return Err(io::Error::other("Could not build the Windows resources"));
    }
    println!("cargo:rustc-link-arg=/MANIFEST:NO");
    println!("cargo:rustc-link-arg={}", output.display());
    Ok(())
}
