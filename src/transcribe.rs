use anyhow::{anyhow, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

pub const SAMPLE_RATE: usize = 16_000;

pub fn decode_to_pcm(path: &Path) -> Result<Vec<f32>> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "f32le", "-ar", "16000", "-ac", "1", "-"])
        .output()
        .context("running ffmpeg (is it installed? `brew install ffmpeg`)")?;

    if !out.status.success() {
        return Err(anyhow!(
            "ffmpeg failed to decode {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    if out.stdout.is_empty() {
        return Err(anyhow!("ffmpeg produced no audio for {}", path.display()));
    }

    Ok(out
        .stdout
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

pub fn model_path_in(dir: &Path, model: &str) -> PathBuf {
    dir.join(format!("ggml-{model}.bin"))
}

pub fn model_url(model: &str) -> String {
    format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{model}.bin")
}

pub fn download_model(model: &str, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut reader = ureq::get(model_url(model)).call()?.into_body().into_reader();
    let tmp = dest.with_extension("part");
    let mut file = std::fs::File::create(&tmp)?;
    std::io::copy(&mut reader, &mut file)?;
    file.flush()?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

pub struct Transcriber {
    ctx: WhisperContext,
    pub model: String,
}

impl Transcriber {
    pub fn load(model_file: &Path, model: &str) -> Result<Self> {
        if !model_file.exists() {
            return Err(anyhow!(
                "model not found at {}; download it with:\n  curl -L -o {} {}",
                model_file.display(),
                model_file.display(),
                model_url(model)
            ));
        }
        let ctx = WhisperContext::new_with_params(model_file, WhisperContextParameters::default())
            .map_err(|e| anyhow!("loading whisper model: {e}"))?;
        Ok(Self { ctx, model: model.to_string() })
    }

    pub fn transcribe(&self, pcm: &[f32], language: &str) -> Result<String> {
        let mut state = self
            .ctx
            .create_state()
            .map_err(|e| anyhow!("creating whisper state: {e}"))?;

        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: 5,
            patience: -1.0,
        });
        if language != "auto" {
            params.set_language(Some(language));
        }
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        state
            .full(params, pcm)
            .map_err(|e| anyhow!("whisper inference failed: {e}"))?;

        let mut text = String::new();
        for segment in state.as_iter() {
            if let Ok(s) = segment.to_str_lossy() {
                text.push_str(&s);
            }
        }
        Ok(text.trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_real_voice_note_to_16khz_mono() {
        let p = std::path::Path::new(
            "/Users/example/whatsapp-mcp/whatsapp-bridge/store/5521970000001@s.whatsapp.net/audio_20260101_000000_00000000000000000000000000000000.ogg",
        );
        if !p.exists() {
            return;
        }
        let pcm = decode_to_pcm(p).unwrap();
        let secs = pcm.len() as f64 / 16_000.0;
        assert!((secs - 13.49).abs() < 0.5, "got {secs}s");
    }

    #[test]
    fn reports_a_decode_failure() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.ogg");
        std::fs::write(&bad, b"not audio").unwrap();
        assert!(decode_to_pcm(&bad).is_err());
    }

    #[test]
    fn resolves_the_model_path_for_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let p = model_path_in(dir.path(), "large-v3-turbo");
        assert!(p.ends_with("ggml-large-v3-turbo.bin"));
    }

    #[test]
    fn builds_the_expected_download_url() {
        assert_eq!(
            model_url("large-v3-turbo"),
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo.bin"
        );
    }
}
