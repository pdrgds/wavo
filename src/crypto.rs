use aes::Aes256;
use anyhow::{anyhow, Result};
use cbc::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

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

pub fn verify_enc_sha256(blob: &[u8], expected: &[u8]) -> Result<()> {
    if expected.is_empty() {
        return Ok(());
    }
    if Sha256::digest(blob).as_slice() != expected {
        return Err(anyhow!("encrypted blob sha256 mismatch (url may have expired)"));
    }
    Ok(())
}

pub fn decrypt_media(blob: &[u8], media_key: &[u8], file_sha256: &[u8]) -> Result<Vec<u8>> {
    if blob.len() <= 10 {
        return Err(anyhow!("encrypted blob too short: {} bytes", blob.len()));
    }
    let keys = derive_keys(media_key)?;
    let (body, mac) = blob.split_at(blob.len() - 10);

    let mut h = Hmac::<Sha256>::new_from_slice(&keys.mac_key)
        .map_err(|e| anyhow!("hmac key error: {e}"))?;
    h.update(&keys.iv);
    h.update(body);
    if &h.finalize().into_bytes()[..10] != mac {
        return Err(anyhow!("HMAC verification failed"));
    }

    let plain = cbc::Decryptor::<Aes256>::new_from_slices(&keys.cipher_key, &keys.iv)
        .map_err(|e| anyhow!("cipher init failed: {e}"))?
        .decrypt_padded_vec::<Pkcs7>(body)
        .map_err(|e| anyhow!("decrypt failed: {e}"))?;

    if !file_sha256.is_empty() && Sha256::digest(&plain).as_slice() != file_sha256 {
        return Err(anyhow!("decrypted audio sha256 mismatch"));
    }
    Ok(plain)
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

    #[test]
    fn decrypts_what_it_encrypts() {
        use aes::Aes256;
        use cbc::cipher::{block_padding::Pkcs7, BlockModeEncrypt, KeyIvInit};
        use hmac::{Hmac, KeyInit, Mac};
        use sha2::{Digest, Sha256};

        let media_key: Vec<u8> = (0u8..32).collect();
        let keys = derive_keys(&media_key).unwrap();
        let plaintext = b"synthetic opus payload".to_vec();

        let body = cbc::Encryptor::<Aes256>::new_from_slices(&keys.cipher_key, &keys.iv)
            .unwrap()
            .encrypt_padded_vec::<Pkcs7>(&plaintext);
        let mut mac = Hmac::<Sha256>::new_from_slice(&keys.mac_key).unwrap();
        mac.update(&keys.iv);
        mac.update(&body);
        let mut blob = body.clone();
        blob.extend_from_slice(&mac.finalize().into_bytes()[..10]);

        let file_sha = Sha256::digest(&plaintext).to_vec();
        let out = decrypt_media(&blob, &media_key, &file_sha).unwrap();
        assert_eq!(out, plaintext);
    }

    #[test]
    fn rejects_a_corrupt_mac() {
        let media_key: Vec<u8> = (0u8..32).collect();
        let blob = vec![0u8; 48];
        assert!(decrypt_media(&blob, &media_key, &[]).is_err());
    }

    #[test]
    fn rejects_a_body_tampered_with_after_the_mac_was_computed() {
        use aes::Aes256;
        use cbc::cipher::{block_padding::Pkcs7, BlockModeEncrypt, KeyIvInit};
        use hmac::{Hmac, KeyInit, Mac};
        use sha2::Sha256;

        let media_key: Vec<u8> = (0u8..32).collect();
        let keys = derive_keys(&media_key).unwrap();
        let plaintext = b"synthetic opus payload".to_vec();

        let mut body = cbc::Encryptor::<Aes256>::new_from_slices(&keys.cipher_key, &keys.iv)
            .unwrap()
            .encrypt_padded_vec::<Pkcs7>(&plaintext);
        let mut mac = Hmac::<Sha256>::new_from_slice(&keys.mac_key).unwrap();
        mac.update(&keys.iv);
        mac.update(&body);
        let tag = mac.finalize().into_bytes();

        body[5] ^= 0xFF;
        let mut blob = body;
        blob.extend_from_slice(&tag[..10]);

        let err = decrypt_media(&blob, &media_key, &[]).unwrap_err();
        assert!(err.to_string().contains("HMAC"));
    }

    #[test]
    fn rejects_a_wrong_expected_plaintext_hash() {
        use aes::Aes256;
        use cbc::cipher::{block_padding::Pkcs7, BlockModeEncrypt, KeyIvInit};
        use hmac::{Hmac, KeyInit, Mac};
        use sha2::{Digest, Sha256};

        let media_key: Vec<u8> = (0u8..32).collect();
        let keys = derive_keys(&media_key).unwrap();
        let plaintext = b"synthetic opus payload".to_vec();

        let body = cbc::Encryptor::<Aes256>::new_from_slices(&keys.cipher_key, &keys.iv)
            .unwrap()
            .encrypt_padded_vec::<Pkcs7>(&plaintext);
        let mut mac = Hmac::<Sha256>::new_from_slice(&keys.mac_key).unwrap();
        mac.update(&keys.iv);
        mac.update(&body);

        let mut blob = body;
        blob.extend_from_slice(&mac.finalize().into_bytes()[..10]);

        let wrong_hash = Sha256::digest(b"not the plaintext").to_vec();
        let err = decrypt_media(&blob, &media_key, &wrong_hash).unwrap_err();
        assert!(err.to_string().contains("sha256"));
    }
}
