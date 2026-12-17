//! The speech model: Whisper base, multilingual, quantized (57 MB). It is downloaded once with
//! `curl` (or `wget`, which some Linux desktops have instead) into Veloce's data folder and
//! checked against its published SHA-256.

use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use sha2::{Digest, Sha256};

const FILE: &str = "ggml-base-q5_1.bin";
const URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin";
const SHA256: &str = "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898";
const BYTES: u64 = 59_707_625;
/// For messages.
pub const SIZE: &str = "57 MB";

/// Where the model lives in `folder`.
pub fn path(folder: &Path) -> PathBuf {
    folder.join(FILE)
}

/// True once the model was downloaded and checked.
pub fn is_ready(folder: &Path) -> bool {
    std::fs::metadata(path(folder)).is_ok_and(|metadata| metadata.len() == BYTES)
}

fn digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Starts downloading the model to `partial` with whichever of curl and wget is installed.
fn download(partial: &Path) -> std::io::Result<Child> {
    let curl = Command::new("curl")
        .args(["--fail", "--location", "--silent", "--show-error"])
        .args(["--retry", "2", "--output"])
        .arg(partial)
        .arg(URL)
        .spawn();
    match curl {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Command::new("wget")
            .args(["--quiet", "--tries=3", "--output-document"])
            .arg(partial)
            .arg(URL)
            .spawn(),
        started => started,
    }
}

/// Downloads the model into `folder` unless it is there; stops when `cancelled` is set.
pub fn fetch(folder: &Path, cancelled: &AtomicBool) -> Result<PathBuf> {
    let target = path(folder);
    if is_ready(folder) {
        return Ok(target);
    }
    std::fs::create_dir_all(folder)
        .with_context(|| format!("cannot create {}", folder.display()))?;
    let partial = folder.join(format!("{FILE}.part"));
    let mut child = download(&partial).with_context(|| {
        format!(
            "neither curl nor wget can download the speech model; download {URL} to {}",
            target.display()
        )
    })?;
    let status = loop {
        if cancelled.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&partial);
            bail!("cancelled");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let _ = std::fs::remove_file(&partial);
        bail!("the speech model download failed ({status})");
    }
    if digest(&partial)? != SHA256 {
        let _ = std::fs::remove_file(&partial);
        bail!("the downloaded speech model is damaged");
    }
    std::fs::rename(&partial, &target)
        .with_context(|| format!("cannot move the model to {}", target.display()))?;
    Ok(target)
}
