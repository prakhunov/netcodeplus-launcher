//! Build a UT99 game tree from real files and switch it in, outside the app.
//!
//! `cargo run -p ncp-host --features ut99 --example ut99_install -- \
//!     <install root> <UT_GOTY_CD1.ISO> <patch.zip> <tag> <amd64|x86>`
//!
//! Does what the UT99 tab's install and update do, with nothing downloaded:
//! the image and the patch archive are taken as given, their digests worked
//! out here. Run it twice
//! on the same root with two different patch archives to watch an update keep
//! the player's files. Off Windows, set `UT99_RUN_PREFIX` to the program that
//! runs `UCC.exe` (e.g. `wine`).

use std::path::Path;

use ncp_host::ut99::stage::{stage, PatchArchive, ProcessRunner, StagePhase};
use ncp_host::ut99::switch::{recover, staging_dir, switch};
use ncp_host::ut99::BuildOptions;
use ncp_manifest::ut99::Arch;
use ncp_manifest::Sha256Digest;
use sha2::{Digest, Sha256};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [root, image, patch, tag, arch] = args.as_slice() else {
        return Err("usage: ut99_install <root> <image> <patch.zip> <tag> <amd64|x86>".into());
    };
    let arch = match arch.as_str() {
        "amd64" => Arch::WindowsAmd64,
        "x86" => Arch::WindowsX86,
        other => return Err(format!("unknown architecture {other:?}").into()),
    };
    let root = Path::new(root);
    let patch = Path::new(patch);
    let sha256 = Sha256Digest::from_bytes(Sha256::digest(std::fs::read(patch)?).into());
    let image = Path::new(image);
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(image)?, &mut hasher)?;
    let image_sha256 = Sha256Digest::from_bytes(hasher.finalize().into());

    let mut runner = match std::env::var("UT99_RUN_PREFIX") {
        Ok(prefix) => ProcessRunner::with_prefix(prefix.split_whitespace().map(String::from)),
        Err(_) => ProcessRunner::new(),
    };
    // Finish or undo a switch a previous run was killed in the middle of.
    println!("recover: {:?}", recover(root)?);
    let staging = staging_dir(root);
    // A tree left by a run that failed part-way is not complete; start over.
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    std::fs::create_dir_all(&staging)?;
    let mut last = None;
    let record = stage(
        image,
        &image_sha256,
        &PatchArchive {
            path: patch,
            tag,
            arch,
            sha256,
            options: BuildOptions::default(),
        },
        &staging,
        &mut runner,
        |phase: StagePhase, done, total| {
            if last != Some(phase) || done == total {
                println!("{phase:?}: {done}/{total}");
                last = Some(phase);
            }
        },
    )?;
    println!("staged {} with {} files", record.tag, record.files.len());

    let summary = switch(root)?;
    println!("{summary:#?}");
    Ok(())
}
