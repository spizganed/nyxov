//! Save a clip by voice: "Jarvis, clip that".
//!
//! Vosk (offline speech recognition) listens for one phrase. The UI downloads
//! the library and the English model into [`nyxov_core::config::voice_dir`]
//! when the user turns it on. Off, nothing here runs or loads.
//!
//! The sound is the one that the microphone track records anyway ([`feed`]).
//! A silence gate keeps the recognizer asleep while nobody talks.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_float, c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, sync_channel};

use libloading::{Library, Symbol};

use crate::mixer::CHANNELS;

/// What the recognizer hears: 16 kHz mono, a third of our 48 kHz.
const RATE: f32 = 16_000.0;
const STEP: usize = 3 * CHANNELS;
/// 100 ms at [`RATE`].
const BLOCK: usize = 1_600;
/// Blocks louder than this (RMS, -52 dBFS) are not silence.
const LOUD: f32 = 0.0025;
/// The gate closes after 0.8 s of silence. Then the phrase is judged.
const QUIET_BLOCKS: u32 = 8;
/// The start of a word is quiet: the gate opens 0.3 s back in time.
const PRE_BLOCKS: usize = 3;
/// How sure the recognizer must be of each word. Real hits in the test had
/// 1.0, "skip that" up to 0.76.
const SURE: f64 = 0.9;

/// The library inside the voice folder. With a `/` in the path Windows does
/// not look next to it for the other DLLs.
pub const LIBRARY: &str = if cfg!(windows) {
    r"lib\libvosk.dll"
} else {
    "lib/libvosk.so"
};
/// The model inside the voice folder.
pub const MODEL: &str = "model";

static FEED: OnceLock<SyncSender<Vec<f32>>> = OnceLock::new();

/// Give microphone sound (48 kHz stereo) to the listener. Free while voice
/// is off. A listener that lags loses sound, the recording never waits.
pub fn feed(samples: &[f32]) {
    if let Some(tx) = FEED.get() {
        let _ = tx.try_send(samples.to_vec());
    }
}

/// The words of a phrase as the model knows them: lower case, no punctuation.
pub fn words(phrase: &str) -> Vec<String> {
    phrase
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Start to listen for `phrase`, once per process. `hit` runs for each time
/// it was said, `failed` when the listener cannot start.
pub fn start(
    dir: &Path,
    phrase: &str,
    hit: impl Fn() + Send + 'static,
    failed: impl FnOnce(String) + Send + 'static,
) {
    // Some seconds of sound, for a CPU that a game keeps busy.
    let (tx, rx) = sync_channel::<Vec<f32>>(500);
    if FEED.set(tx).is_err() {
        return;
    }
    let (dir, words) = (dir.to_path_buf(), words(phrase));
    let run = move || {
        nyxov_core::debug::background_thread();
        let vosk = match Vosk::open(&dir, &words) {
            Ok(v) => v,
            Err(e) => return failed(e),
        };
        log::info!("voice: listening for \"{}\"", words.join(" "));
        let mut gate = Gate::default();
        for chunk in rx {
            gate.push(&chunk, |sound| match sound {
                Sound::Speech(block) => {
                    if vosk.accept(block) && said(&vosk.result(), &words) {
                        hit();
                    }
                }
                Sound::End => {
                    if said(&vosk.final_result(), &words) {
                        hit();
                    }
                }
            });
        }
    };
    if let Err(e) = std::thread::Builder::new()
        .name("nyxov-voice".into())
        .spawn(run)
    {
        log::warn!("voice: {e}");
    }
}

enum Sound<'a> {
    Speech(&'a [f32]),
    /// The speech is over.
    End,
}

/// Makes 16 kHz mono blocks and leaves out the silence.
#[derive(Default)]
struct Gate {
    rest: Vec<f32>,
    block: Vec<f32>,
    before: VecDeque<Vec<f32>>,
    open: bool,
    quiet: u32,
}

impl Gate {
    fn push(&mut self, samples: &[f32], mut out: impl FnMut(Sound)) {
        self.rest.extend_from_slice(samples);
        let whole = self.rest.len() / STEP * STEP;
        for s in self.rest[..whole].as_chunks::<STEP>().0 {
            self.block.push(s.iter().sum::<f32>() / STEP as f32);
            if self.block.len() < BLOCK {
                continue;
            }
            let block = std::mem::replace(&mut self.block, Vec::with_capacity(BLOCK));
            let rms = (block.iter().map(|s| s * s).sum::<f32>() / BLOCK as f32).sqrt();
            self.quiet = if rms > LOUD { 0 } else { self.quiet + 1 };
            if self.quiet == 0 && !self.open {
                self.open = true;
                self.before.drain(..).for_each(|b| out(Sound::Speech(&b)));
            }
            if self.open {
                out(Sound::Speech(&block));
                if self.quiet >= QUIET_BLOCKS {
                    self.open = false;
                    out(Sound::End);
                }
            } else {
                if self.before.len() == PRE_BLOCKS {
                    self.before.pop_front();
                }
                self.before.push_back(block);
            }
        }
        self.rest.drain(..whole);
    }
}

/// True when a result of Vosk has all `words` in a row, each one sure.
fn said(json: &str, words: &[String]) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    let heard = v["result"].as_array().map_or(&[][..], Vec::as_slice);
    !words.is_empty()
        && heard.windows(words.len()).any(|w| {
            w.iter().zip(words).all(|(h, word)| {
                h["word"] == word.as_str() && h["conf"].as_f64().is_some_and(|c| c >= SURE)
            })
        })
}

type Accept = unsafe extern "C" fn(*mut c_void, *const c_float, c_int) -> c_int;
type Text = unsafe extern "C" fn(*mut c_void) -> *const c_char;

/// A recognizer that knows only the phrase. It lives as long as the process,
/// so nothing frees it.
struct Vosk {
    recognizer: *mut c_void,
    accept: Accept,
    result: Text,
    final_result: Text,
    _lib: Library,
}

impl Vosk {
    fn open(dir: &Path, words: &[String]) -> Result<Self, String> {
        if words.is_empty() {
            return Err("the phrase is empty".into());
        }
        let path = dir.join(LIBRARY);
        let text = |e: libloading::Error| format!("{}: {e}", path.display());
        // SAFETY: the UI checked the hash of this library when it was
        // downloaded. Its start code has no needs of its own.
        #[cfg(not(windows))]
        let lib = unsafe { Library::new(&path) }.map_err(text)?;
        // SAFETY: as above. The flag finds the other DLLs next to it.
        #[cfg(windows)]
        let lib: Library = unsafe {
            use libloading::os::windows::{LOAD_WITH_ALTERED_SEARCH_PATH, Library as Win};
            Win::load_with_flags(&path, LOAD_WITH_ALTERED_SEARCH_PATH)
        }
        .map_err(text)?
        .into();
        let model = dir.join(MODEL);
        let model = CString::new(model.to_str().ok_or("the folder name is not UTF-8")?)
            .map_err(|e| e.to_string())?;
        let grammar = CString::new(serde_json::json!([words.join(" "), "[unk]"]).to_string())
            .map_err(|e| e.to_string())?;
        // SAFETY: names and types are those of `vosk_api.h` 0.3.45. The
        // strings live through the calls, and both pointers are checked.
        unsafe {
            let log: Symbol<unsafe extern "C" fn(c_int)> =
                lib.get(b"vosk_set_log_level\0").map_err(text)?;
            let new_model: Symbol<unsafe extern "C" fn(*const c_char) -> *mut c_void> =
                lib.get(b"vosk_model_new\0").map_err(text)?;
            let find: Symbol<unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int> =
                lib.get(b"vosk_model_find_word\0").map_err(text)?;
            let new: Symbol<
                unsafe extern "C" fn(*mut c_void, c_float, *const c_char) -> *mut c_void,
            > = lib.get(b"vosk_recognizer_new_grm\0").map_err(text)?;
            let set_words: Symbol<unsafe extern "C" fn(*mut c_void, c_int)> =
                lib.get(b"vosk_recognizer_set_words\0").map_err(text)?;
            let accept = *lib
                .get::<Accept>(b"vosk_recognizer_accept_waveform_f\0")
                .map_err(text)?;
            let result = *lib.get::<Text>(b"vosk_recognizer_result\0").map_err(text)?;
            let final_result = *lib
                .get::<Text>(b"vosk_recognizer_final_result\0")
                .map_err(text)?;
            log(-1);
            let model = new_model(model.as_ptr());
            if model.is_null() {
                return Err(format!("cannot read the model in {}", dir.display()));
            }
            for word in words {
                let c = CString::new(word.as_str()).map_err(|e| e.to_string())?;
                if find(model, c.as_ptr()) < 0 {
                    return Err(format!("the English model does not know \"{word}\""));
                }
            }
            let recognizer = new(model, RATE, grammar.as_ptr());
            if recognizer.is_null() {
                return Err("the recognizer did not start".into());
            }
            set_words(recognizer, 1);
            Ok(Self {
                recognizer,
                accept,
                result,
                final_result,
                _lib: lib,
            })
        }
    }

    /// True when Vosk heard the end of a sentence: `result` has it.
    fn accept(&self, block: &[f32]) -> bool {
        // Vosk wants the range of 16-bit samples.
        let loud: Vec<f32> = block.iter().map(|s| s * 32_768.0).collect();
        // SAFETY: the recognizer is valid, the pointer has `len` samples.
        unsafe { (self.accept)(self.recognizer, loud.as_ptr(), loud.len() as c_int) > 0 }
    }

    fn result(&self) -> String {
        self.text(self.result)
    }

    fn final_result(&self) -> String {
        self.text(self.final_result)
    }

    fn text(&self, f: Text) -> String {
        // SAFETY: the recognizer is valid. The string is ours until the next
        // call, and is copied before it.
        unsafe {
            let p = f(self.recognizer);
            if p.is_null() {
                return String::new();
            }
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phrase_becomes_plain_words() {
        assert_eq!(words("Jarvis, clip that!"), ["jarvis", "clip", "that"]);
        assert_eq!(words("  don't  STOP "), ["don't", "stop"]);
        assert!(words(" ,. ").is_empty());
    }

    #[test]
    fn only_a_sure_whole_phrase_counts() {
        let w = words("jarvis clip that");
        let json = |list: &[(&str, f64)]| {
            let list: Vec<_> = (list.iter())
                .map(|(w, c)| serde_json::json!({"word": w, "conf": c}))
                .collect();
            serde_json::json!({ "result": list }).to_string()
        };
        let good = [
            ("[unk]", 0.4),
            ("jarvis", 1.0),
            ("clip", 0.95),
            ("that", 1.0),
        ];
        assert!(said(&json(&good), &w));
        assert!(!said(&json(&good[..3]), &w));
        assert!(!said(
            &json(&[("jarvis", 1.0), ("clip", 0.76), ("that", 1.0)]),
            &w
        ));
        assert!(!said(r#"{"text": ""}"#, &w));
        assert!(!said("", &w));
        assert!(!said(&json(&good), &[]));
    }

    #[test]
    fn silence_never_reaches_the_recognizer() {
        let mut gate = Gate::default();
        let (mut speech, mut ends) = (0, 0);
        let mut run = |level: f32, ms: usize| {
            // Odd pieces: a chunk may end inside a sample group.
            let samples = vec![level; ms * 48 * CHANNELS];
            for part in samples.chunks(1_001) {
                gate.push(part, |s| match s {
                    Sound::Speech(b) => {
                        assert_eq!(b.len(), BLOCK);
                        speech += 1;
                    }
                    Sound::End => ends += 1,
                });
            }
            (speech, ends)
        };
        assert_eq!(run(0.001, 5_000), (0, 0));
        // 3 blocks from before, 10 of speech.
        assert_eq!(run(0.1, 1_000), (13, 0));
        assert_eq!(run(0.0, 5_000), (13 + QUIET_BLOCKS as usize, 1));
    }

    /// Real speech. `NYXOV_VOICE_TEST`: a folder with `voice` (what Settings
    /// downloads) and 16-bit 48 kHz stereo WAV files. A name that starts with
    /// `p` says the phrase, all others do not.
    #[test]
    #[ignore = "needs the download and speech files"]
    fn hears_the_phrase_in_real_speech() {
        let dir = std::path::PathBuf::from(std::env::var("NYXOV_VOICE_TEST").unwrap());
        let words = words("Jarvis, clip that");
        let vosk = Vosk::open(&dir.join("voice"), &words).unwrap();
        let mut files: Vec<_> = (std::fs::read_dir(&dir).unwrap().flatten())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "wav"))
            .collect();
        files.sort();
        assert!(files.len() > 1);
        for file in files {
            let wav = std::fs::read(&file).unwrap();
            let mut sound: Vec<f32> = (wav[44..].as_chunks::<2>().0.iter())
                .map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0)
                .collect();
            sound.resize(sound.len() + 48_000 * CHANNELS * 2, 0.0);
            let (mut gate, mut hits) = (Gate::default(), 0);
            for part in sound.chunks(960) {
                gate.push(part, |s| {
                    let heard = match s {
                        Sound::Speech(b) => vosk.accept(b).then(|| vosk.result()),
                        Sound::End => Some(vosk.final_result()),
                    };
                    hits += u32::from(heard.is_some_and(|h| said(&h, &words)));
                });
            }
            let name = file.file_name().unwrap().to_string_lossy();
            println!("{name}: {hits}");
            assert_eq!(hits, u32::from(name.starts_with('p')), "{name}");
        }
    }
}
