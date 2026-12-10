//! Private, in-process English transcription for downloaded voice messages.
//!
//! One `base.en` whisper.cpp context is shared by every account. Calls take a
//! global lock, which keeps the model warm and prevents several voice notes
//! from competing for the CPU or Metal device at once. Message audio and the
//! resulting words never leave this process.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// The English-only model Declan uses: a good speed/accuracy point for short speech.
pub const MODEL_FILE: &str = "ggml-base.en.bin";
/// Pinned model revision, rather than a moving `main` download.
const MODEL_URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/0b364b566045a405be7225ee1e415a073e04da77/ggml-base.en.bin";
const MODEL_BYTES: u64 = 147_964_211;
const MODEL_SHA256: &str = "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002";
const SILENCE_RMS: f32 = 0.002;
const MIN_SAMPLES: usize = 16_000 / 4;

struct Engine {
    path: PathBuf,
    context: WhisperContext,
}

static ENGINE: OnceLock<Mutex<Option<Engine>>> = OnceLock::new();

/// A finished local transcription, including the useful no-speech outcome.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Text(String),
    NoSpeech,
}

/// Whether the verified model is ready without doing a full-file hash on the caller.
pub fn model_ready(directory: &Path) -> bool {
    let model = directory.join(MODEL_FILE);
    let marker = directory.join(format!("{MODEL_FILE}.sha256"));
    model
        .metadata()
        .is_ok_and(|metadata| metadata.len() == MODEL_BYTES)
        && fs::read_to_string(marker).is_ok_and(|digest| digest.trim() == MODEL_SHA256)
}

/// Downloads the model when needed, decodes `path`, and transcribes it.
///
/// `download` receives whole percentages while the model is fetched. `started`
/// fires after this job reaches the shared recognizer and before model loading
/// or inference, so a queued bubble can change to its active state.
pub fn run(
    directory: &Path,
    path: &Path,
    mut download: impl FnMut(u8),
    mut started: impl FnMut(),
) -> Result<Outcome, String> {
    let bytes =
        fs::read(path).map_err(|error| format!("Could not read the voice note: {error}"))?;
    let samples = crate::voice::decode(&bytes)?;
    let samples = downsample_48k(&samples);
    if !has_speech(&samples) {
        return Ok(Outcome::NoSpeech);
    }

    let lock = ENGINE.get_or_init(|| Mutex::new(None));
    let mut engine = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let model = ensure_model(directory, &mut download)?;
    started();
    if engine.as_ref().is_none_or(|engine| engine.path != model) {
        *engine = Some(Engine {
            context: load_context(&model)?,
            path: model,
        });
    }
    transcribe(
        &engine
            .as_ref()
            .expect("the context was just loaded")
            .context,
        &samples,
    )
}

fn ensure_model(directory: &Path, progress: &mut impl FnMut(u8)) -> Result<PathBuf, String> {
    let model = directory.join(MODEL_FILE);
    if model_ready(directory) {
        return Ok(model);
    }
    create_private_dir(directory)
        .map_err(|error| format!("Could not create the speech-model folder: {error}"))?;
    let marker = directory.join(format!("{MODEL_FILE}.sha256"));

    // A complete model copied here by hand is accepted after one background
    // hash. Later starts use the tiny marker instead of hashing 148 MB again.
    if model
        .metadata()
        .is_ok_and(|metadata| metadata.len() == MODEL_BYTES)
        && hash_file(&model).is_ok_and(|digest| digest == MODEL_SHA256)
    {
        fs::write(&marker, format!("{MODEL_SHA256}\n"))
            .map_err(|error| format!("Could not record the speech model: {error}"))?;
        return Ok(model);
    }

    let partial = directory.join(format!("{MODEL_FILE}.part"));
    let _ = fs::remove_file(&partial);
    progress(0);
    crate::proxy::https_ready();
    let mut builder = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(20 * 60));
    if let Some(proxy) = crate::proxy::reqwest_proxy() {
        builder = builder.proxy(proxy);
    }
    let client = builder
        .build()
        .map_err(|error| format!("Could not prepare the speech-model download: {error}"))?;
    let mut response = client
        .get(MODEL_URL)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| format!("Could not download the speech model: {error}"))?;
    if response
        .content_length()
        .is_some_and(|length| length > MODEL_BYTES)
    {
        return Err("The speech-model download was larger than expected".to_owned());
    }

    let result = (|| {
        let mut file = File::create(&partial)
            .map_err(|error| format!("Could not save the speech model: {error}"))?;
        let mut digest = Sha256::new();
        let mut received = 0u64;
        let mut announced = 0u8;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = response
                .read(&mut buffer)
                .map_err(|error| format!("Could not download the speech model: {error}"))?;
            if read == 0 {
                break;
            }
            received = received.saturating_add(read as u64);
            if received > MODEL_BYTES {
                return Err("The speech-model download was larger than expected".to_owned());
            }
            file.write_all(&buffer[..read])
                .map_err(|error| format!("Could not save the speech model: {error}"))?;
            digest.update(&buffer[..read]);
            let percent = ((received.saturating_mul(100) / MODEL_BYTES).min(100)) as u8;
            if percent != announced {
                announced = percent;
                progress(percent);
            }
        }
        file.sync_all()
            .map_err(|error| format!("Could not finish saving the speech model: {error}"))?;
        if received != MODEL_BYTES || hex_digest(digest.finalize().as_slice()) != MODEL_SHA256 {
            return Err("The speech-model download did not pass verification".to_owned());
        }
        if model.exists() {
            fs::remove_file(&model)
                .map_err(|error| format!("Could not replace the speech model: {error}"))?;
        }
        fs::rename(&partial, &model)
            .map_err(|error| format!("Could not install the speech model: {error}"))?;
        fs::write(&marker, format!("{MODEL_SHA256}\n"))
            .map_err(|error| format!("Could not record the speech model: {error}"))?;
        progress(100);
        Ok(model.clone())
    })();
    if result.is_err() {
        let _ = fs::remove_file(partial);
    }
    result
}

fn load_context(path: &Path) -> Result<WhisperContext, String> {
    let mut parameters = WhisperContextParameters::default();
    parameters.use_gpu(cfg!(target_os = "macos"));
    match WhisperContext::new_with_params(path, parameters) {
        Ok(context) => Ok(context),
        Err(gpu_error) if cfg!(target_os = "macos") => {
            log::warn!("Metal speech recognition was unavailable; using the CPU: {gpu_error}");
            let mut parameters = WhisperContextParameters::default();
            parameters.use_gpu(false);
            WhisperContext::new_with_params(path, parameters)
                .map_err(|error| format!("Could not load the speech model: {error}"))
        }
        Err(error) => Err(format!("Could not load the speech model: {error}")),
    }
}

fn transcribe(context: &WhisperContext, samples: &[f32]) -> Result<Outcome, String> {
    let mut parameters = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    parameters.set_language(Some("en"));
    parameters.set_translate(false);
    parameters.set_no_context(true);
    parameters.set_no_timestamps(true);
    parameters.set_print_special(false);
    parameters.set_print_progress(false);
    parameters.set_print_realtime(false);
    parameters.set_print_timestamps(false);
    parameters.set_suppress_blank(true);
    parameters.set_suppress_nst(true);
    let threads = std::thread::available_parallelism()
        .map(|threads| threads.get().min(4) as i32)
        .unwrap_or(4);
    parameters.set_n_threads(threads);

    let mut state = context
        .create_state()
        .map_err(|error| format!("Could not prepare speech recognition: {error}"))?;
    state
        .full(parameters, samples)
        .map_err(|error| format!("Could not transcribe the voice note: {error}"))?;
    let raw = state
        .as_iter()
        .map(|segment| segment.to_string())
        .collect::<String>();
    Ok(spoken_text(&raw).map_or(Outcome::NoSpeech, Outcome::Text))
}

fn downsample_48k(samples: &[f32]) -> Vec<f32> {
    samples
        .as_chunks::<3>()
        .0
        .iter()
        .map(|frame| (frame[0] + frame[1] + frame[2]) / 3.0)
        .collect()
}

fn has_speech(samples: &[f32]) -> bool {
    if samples.len() < MIN_SAMPLES {
        return false;
    }
    let power = samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32;
    power.sqrt() >= SILENCE_RMS
}

/// Removes Whisper's non-spoken stage directions and normalizes whitespace.
fn spoken_text(raw: &str) -> Option<String> {
    let mut without_brackets = String::with_capacity(raw.len());
    let mut bracket = false;
    for character in raw.chars() {
        match character {
            '[' => bracket = true,
            ']' if bracket => {
                bracket = false;
                without_brackets.push(' ');
            }
            _ if !bracket => without_brackets.push(character),
            _ => {}
        }
    }
    let trimmed = without_brackets.trim();
    let without_aside = if trimmed.starts_with('(')
        && trimmed.ends_with(')')
        && !trimmed[1..trimmed.len() - 1].contains(['(', ')'])
    {
        ""
    } else {
        trimmed
    };
    let text = without_aside
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn hash_file(path: &Path) -> Result<String, std::io::Error> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex_digest(digest.finalize().as_slice()))
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(HEX[usize::from(byte >> 4)] as char);
        text.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    text
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_slips_do_not_reach_whisper() {
        assert!(!has_speech(&vec![0.0; MIN_SAMPLES]));
        assert!(!has_speech(&vec![0.5; MIN_SAMPLES - 1]));
        assert!(has_speech(&vec![0.01; MIN_SAMPLES]));
    }

    #[test]
    fn downsampling_averages_each_three_source_samples() {
        assert_eq!(downsample_48k(&[0.0, 0.3, 0.6, -0.3, 0.0, 0.3]), [0.3, 0.0]);
    }

    #[test]
    fn stage_directions_are_not_transcripts() {
        assert_eq!(spoken_text(" [BLANK_AUDIO] "), None);
        assert_eq!(spoken_text("(silence)"), None);
        assert_eq!(
            spoken_text(" Hello   [MUSIC] there. "),
            Some("Hello there.".into())
        );
        assert_eq!(
            spoken_text("Say this (quietly), please."),
            Some("Say this (quietly), please.".into())
        );
    }
}
