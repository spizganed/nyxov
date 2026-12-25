//! The download for "save by voice" (`nyxov_audio::voice`): the Vosk library
//! and its small English model, from their makers, with pinned hashes.

use std::fs;
use std::io::{Read, Seek};
use std::path::Path;

use nyxov_audio::voice::{LIBRARY, MODEL};
use nyxov_core::config::voice_dir;

use crate::i18n::tf;

struct Part {
    url: &'static str,
    sha256: &'static str,
    /// The folder that gets the content of the one folder in the zip.
    dir: &'static str,
}

#[cfg(not(windows))]
const ENGINE: Part = Part {
    url: "https://github.com/alphacep/vosk-api/releases/download/v0.3.45/vosk-linux-x86_64-0.3.45.zip",
    sha256: "bbdc8ed85c43979f6443142889770ea95cbfbc56cffb5c5dcd73afa875c5fbb2",
    dir: "lib",
};
#[cfg(windows)]
const ENGINE: Part = Part {
    url: "https://github.com/alphacep/vosk-api/releases/download/v0.3.45/vosk-win64-0.3.45.zip",
    sha256: "f1dcc9cca460630f81ea8f71794f69c80bed6556d2a4e6237b5785e1d2dff34b",
    dir: "lib",
};
const SPEECH: Part = Part {
    url: "https://alphacephei.com/vosk/models/vosk-model-small-en-us-0.15.zip",
    sha256: "30f26242c4eb449f948e42cb302dd7a686cb29a3423a8367f99ff41780942498",
    dir: MODEL,
};

/// The size of the download in MB, for the text in Settings.
pub const DOWNLOAD_MB: u32 = if cfg!(windows) { 56 } else { 48 };

/// False where it cannot work: the engine is for x86-64, and the Store does
/// not let an app load programs from elsewhere.
pub fn offered() -> bool {
    #[cfg(windows)]
    if nyxov_core::store::folder().is_some() {
        return false;
    }
    cfg!(target_arch = "x86_64")
}

pub fn installed() -> bool {
    let dir = voice_dir();
    dir.join(LIBRARY).is_file() && dir.join(MODEL).is_dir()
}

/// Download and unpack what is missing. Blocks.
pub fn install() -> Result<(), String> {
    if installed() {
        return Ok(());
    }
    let dir = voice_dir();
    // The folder gets its name when all is there, so half a download never
    // counts as installed.
    let part = dir.with_extension("part");
    let _ = fs::remove_dir_all(&part);
    let done = fill(&part).and_then(|()| {
        let _ = fs::remove_dir_all(&dir);
        fs::rename(&part, &dir).map_err(|e| cannot_write(&dir, e))
    });
    if done.is_err() {
        let _ = fs::remove_dir_all(&part);
    }
    done
}

fn fill(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| cannot_write(dir, e))?;
    for p in [ENGINE, SPEECH] {
        let zip = dir.join("download.zip");
        if crate::update::download(p.url, &zip)? != p.sha256 {
            return Err(tf(
                "The download from {0} is not the expected file.",
                &[&p.url],
            ));
        }
        let file = fs::File::open(&zip).map_err(|e| cannot_write(&zip, e))?;
        unpack(file, &dir.join(p.dir)).map_err(|e| cannot_write(dir, e))?;
        let _ = fs::remove_file(&zip);
    }
    Ok(())
}

fn cannot_write(path: &Path, e: std::io::Error) -> String {
    tf("Cannot write {0}: {1}", &[&path.display(), &e])
}

/// Unpack the files of `zip` into `to`, without the top folder.
fn unpack(zip: impl Read + Seek, to: &Path) -> std::io::Result<()> {
    let mut zip = zip::ZipArchive::new(zip)?;
    for ix in 0..zip.len() {
        let mut entry = zip.by_index(ix)?;
        // `enclosed_name` refuses a path that leaves the folder.
        let Some(name) = entry.enclosed_name().filter(|_| entry.is_file()) else {
            continue;
        };
        let path = to.join(name.components().skip(1).collect::<std::path::PathBuf>());
        // Only for compilers, 16 MB.
        if path.extension().is_some_and(|e| e == "lib") {
            continue;
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        std::io::copy(&mut entry, &mut fs::File::create(&path)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real download, into `NYXOV_STATE_DIR`.
    #[test]
    #[ignore = "needs the network"]
    fn the_download_is_complete() {
        assert!(std::env::var_os("NYXOV_STATE_DIR").is_some());
        install().unwrap();
        assert!(installed());
        assert!(!voice_dir().with_extension("part").exists());
        // The second time nothing is left to do.
        install().unwrap();
    }
}
