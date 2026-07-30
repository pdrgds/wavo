use anyhow::{anyhow, Result};
use hkdf::Hkdf;
use sha2::Sha256;

pub const AUDIO_INFO: &[u8] = b"WhatsApp Audio Keys";

pub struct MediaKeys {
    pub iv: [u8; 16],
    pub cipher_key: [u8; 32],
    pub mac_key: [u8; 32],
}

pub fn derive_keys(media_key: &[u8]) -> Result<MediaKeys> {
    let hk = Hkdf::<Sha256>::new(Some(&[0u8; 32]), media_key);
    let mut okm = [0u8; 112];
    hk.expand(AUDIO_INFO, &mut okm)
        .map_err(|e| anyhow!("hkdf expand failed: {e}"))?;

    let mut keys = MediaKeys {
        iv: [0u8; 16],
        cipher_key: [0u8; 32],
        mac_key: [0u8; 32],
    };
    keys.iv.copy_from_slice(&okm[..16]);
    keys.cipher_key.copy_from_slice(&okm[16..48]);
    keys.mac_key.copy_from_slice(&okm[48..80]);
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_known_audio_keys() {
        let media_key: Vec<u8> = (0u8..32).collect();
        let keys = derive_keys(&media_key).unwrap();
        assert_eq!(hex::encode(keys.iv), "13f8935709c20e2e8b0680f81b0dd5fb");
        assert_eq!(
            hex::encode(keys.cipher_key),
            "a61016c0347747b75bb8a8f6d7bcdb863ac5eb702662755054fe77db27b7c1c0"
        );
        assert_eq!(
            hex::encode(keys.mac_key),
            "9ec93580944b6656b0babacf55026028ff6c68bb134a4fd082c12b5463a3bb79"
        );
    }
}
