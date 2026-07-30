use anyhow::{anyhow, Context, Result};
use std::path::Path;
use std::process::Command;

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
}
