//! Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) helper for sealing Ed25519 private keys
//! and pairing secrets at rest in `%APPDATA%\LumaDesk\host_config.json`.

use anyhow::{anyhow, Result};
use base64::Engine as _;
use windows::Win32::Foundation::LocalFree;
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

pub fn protect_bytes_b64(plaintext: &[u8]) -> Result<String> {
    unsafe {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: plaintext.len() as u32,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &mut input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| anyhow!("DPAPI CryptProtectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize);
        let b64 = base64::engine::general_purpose::STANDARD.encode(slice);
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(output.pbData as _));
        Ok(b64)
    }
}

pub fn unprotect_bytes_b64(b64: &str) -> Result<Vec<u8>> {
    let raw = base64::engine::general_purpose::STANDARD.decode(b64)?;
    unsafe {
        let mut input = CRYPT_INTEGER_BLOB {
            cbData: raw.len() as u32,
            pbData: raw.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &mut input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| anyhow!("DPAPI CryptUnprotectData failed: {e}"))?;
        let slice = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(output.pbData as _));
        Ok(slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip() {
        let secret = [0x5Au8; 32];
        let sealed = protect_bytes_b64(&secret).unwrap();
        let opened = unprotect_bytes_b64(&sealed).unwrap();
        assert_eq!(opened, secret);
    }
}
