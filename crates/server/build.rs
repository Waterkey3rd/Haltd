//! The web UI is embedded from `webui/dist`. Rust code must also build before
//! `npm run build` has ever run, so a stub page stands in for it.

use std::fs;
use std::path::Path;
use std::process::Command;

const STUB: &str = "<!doctype html><title>haltd</title>\
<p>The web UI was not built. Run <code>npm install &amp;&amp; npm run build</code> in <code>webui/</code> \
and rebuild haltd.</p>";

fn main() {
    let dist = Path::new("../../webui/dist");
    if !dist.join("index.html").exists() {
        fs::create_dir_all(dist).expect("creating webui/dist");
        fs::write(dist.join("index.html"), STUB).expect("writing the stub page");
    }
    println!("cargo::rerun-if-changed=../../webui/dist");
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=HALTD_BUILD_ID");
    println!("cargo::rerun-if-changed=../../.git/HEAD");
    println!("cargo::rerun-if-changed=../../.git/logs/HEAD");
    println!("cargo::rerun-if-changed=src/rpc/entry_gate.rs");

    if let Ok(explicit) = std::env::var("HALTD_BUILD_ID") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            println!("cargo::rustc-env=HALTD_BUILD_ID={trimmed}");
            return;
        }
    }

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let repo_root = Path::new("../..");
    let git_sha = Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .current_dir(repo_root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let build_id = match git_sha {
        Some(sha) => format!("{version}+{sha}"),
        None => format!("haltd-{version}"),
    };
    println!("cargo::rustc-env=HALTD_BUILD_ID={build_id}");
}
