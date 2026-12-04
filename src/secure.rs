//! Cifrado local con DPAPI de Windows (sólo el usuario actual puede descifrar).
//! Se usa para guardar los tokens de Twitch en disco.

use anyhow::{Context, bail};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

/// Copia el contenido de un blob devuelto por DPAPI y libera su memoria.
fn take_blob(blob: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if blob.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: DPAPI garantiza que `pbData` apunta a `cbData` bytes válidos que reservó con
    // LocalAlloc; los copiamos antes de liberarlos y no volvemos a usar el puntero.
    let data = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize) }.to_vec();
    // SAFETY: la memoria fue reservada por DPAPI con LocalAlloc y se libera una sola vez.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(blob.pbData.cast())));
    }
    data
}

fn input_blob(data: &[u8]) -> anyhow::Result<CRYPT_INTEGER_BLOB> {
    let len = u32::try_from(data.len()).context("datos demasiado grandes para DPAPI")?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: data.as_ptr().cast_mut(),
    })
}

pub fn protect(plain: &[u8]) -> anyhow::Result<Vec<u8>> {
    let input = input_blob(plain)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` apunta a `plain`, que vive durante toda la llamada; DPAPI no lo modifica.
    // `output` es un blob vacío que DPAPI rellena y que liberamos en `take_blob`.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .context("CryptProtectData falló")?;
    Ok(take_blob(output))
}

pub fn unprotect(cipher: &[u8]) -> anyhow::Result<Vec<u8>> {
    if cipher.is_empty() {
        bail!("datos cifrados vacíos");
    }
    let input = input_blob(cipher)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: igual que en `protect`; `cipher` vive durante toda la llamada.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .context("CryptUnprotectData falló (¿otro usuario de Windows?)")?;
    Ok(take_blob(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let secret = b"token-de-prueba-123";
        let enc = protect(secret).expect("cifrar");
        assert_ne!(enc.as_slice(), secret.as_slice());
        let dec = unprotect(&enc).expect("descifrar");
        assert_eq!(dec, secret);
    }

    #[test]
    fn garbage_fails() {
        assert!(unprotect(&[1, 2, 3, 4]).is_err());
        assert!(unprotect(&[]).is_err());
    }
}
