//! Passes the current commit to the program, for the version in the settings,
//! and gives the program its icon on Windows.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if let Some(commit) = git(&["rev-parse", "--short", "HEAD"]) {
        println!("cargo::rustc-env=PORTSIDE_COMMIT={commit}");
    }
    // The log of HEAD grows with every commit and every switch to another branch.
    for name in ["HEAD", "logs/HEAD"] {
        let path = git(&["rev-parse", "--git-path", name]);
        if let Some(path) = path.filter(|path| Path::new(path).exists()) {
            println!("cargo::rerun-if-changed={path}");
        }
    }
    windows_resources();
}

/// What Explorer and the taskbar show. No manifest, GPUI already adds one.
fn windows_resources() {
    const ICON: &str = "assets/icon/portside.ico";
    println!("cargo::rerun-if-changed={ICON}");
    // A build script runs on the host, so this cannot be a `cfg`.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // Its ID for the icon is 1, the one GPUI loads for the window.
        winresource::WindowsResource::new()
            .set_icon(ICON)
            .set("ProductName", "Portside")
            .set("FileDescription", "Portside")
            .compile()
            .expect("the Windows resources can be compiled");
    }
}

/// The output of `git`, or nothing outside a repository or without Git.
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !text.trim().is_empty()).then(|| text.trim().to_owned())
}
