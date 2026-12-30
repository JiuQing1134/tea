//! At-rest protection for stored secrets (provider API keys).
//!
//! On Windows the plaintext is encrypted with DPAPI (`CryptProtectData`,
//! current-user scope, no UI prompt) and stored as `dpapi:v1:<lowercase hex>`.
//! On other platforms the plaintext is returned unchanged; configuration files
//! are written owner-private (mode `0600` on Unix) by
//! [`crate::write_private_atomic`].
//!
//! Values without the [`PROTECTED_PREFIX`] are legacy plaintext and are
//! returned as-is by [`unprotect_secret`]; the next save protects them.

/// Prefix of a DPAPI-protected secret (`dpapi:v1:<lowercase hex ciphertext>`).
pub const PROTECTED_PREFIX: &str = "dpapi:v1:";

/// True when `stored` carries the [`PROTECTED_PREFIX`] marker.
pub fn is_protected(stored: &str) -> bool {
    stored.starts_with(PROTECTED_PREFIX)
}

/// Protect `plain` for storage at rest.
///
/// Empty input stays empty (no ciphertext is produced). On Windows the result
/// is [`PROTECTED_PREFIX`] plus the lowercase hex DPAPI ciphertext; on other
/// platforms `plain` is returned unchanged.
pub fn protect_secret(plain: &str) -> Result<String, String> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    #[cfg(windows)]
    {
        let cipher = dpapi::protect(plain.as_bytes())?;
        let hex = hex_encode(&cipher);
        Ok(format!("{PROTECTED_PREFIX}{hex}"))
    }
    #[cfg(not(windows))]
    {
        Ok(plain.to_string())
    }
}

/// Recover the original secret from its stored form.
///
/// A value without [`PROTECTED_PREFIX`] is legacy plaintext and is returned
/// unchanged. A prefixed value is decrypted on Windows; on other platforms it
/// is an error (it can only be decrypted on Windows by the same user). Invalid
/// or tampered ciphertext is also an error — partial or garbage data is never
/// returned.
pub fn unprotect_secret(stored: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        let Some(hex) = stored.strip_prefix(PROTECTED_PREFIX) else {
            return Ok(stored.to_string());
        };
        let cipher = hex_decode(hex).map_err(|e| format!("invalid protected secret: {e}"))?;
        if cipher.is_empty() {
            return Err("invalid protected secret: empty ciphertext".to_string());
        }
        let plain = dpapi::unprotect(&cipher)?;
        String::from_utf8(plain).map_err(|_| "invalid protected secret: decrypted bytes are not UTF-8".to_string())
    }
    #[cfg(not(windows))]
    {
        if is_protected(stored) {
            Err("secret was protected with Windows DPAPI (dpapi:v1:) and can only be decrypted on Windows by the same user".to_string())
        } else {
            Ok(stored.to_string())
        }
    }
}

/// Lowercase hex encoding (no external crates).
#[cfg(any(windows, test))]
fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode a hex string into bytes; rejects odd lengths and non-hex characters.
#[cfg(any(windows, test))]
fn hex_decode(hex: &str) -> Result<Vec<u8>, String> {
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err("odd-length hex payload".to_string());
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = nibble(pair[0]).ok_or_else(|| "non-hex character in payload".to_string())?;
        let lo = nibble(pair[1]).ok_or_else(|| "non-hex character in payload".to_string())?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;
    use std::ptr;

    /// Win32 `DATA_BLOB` (wincrypt.h): byte length + data pointer.
    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    /// `CRYPTPROTECT_UI_FORBIDDEN`: never display a UI prompt from the CLI.
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32", kind = "raw-dylib")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            pp_sz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    /// Copy a DPAPI output blob into a `Vec<u8>` and release it with `LocalFree`.
    fn take_output(output: DataBlob, call: &str) -> Result<Vec<u8>, String> {
        if output.pb_data.is_null() {
            return Err(format!("{call} returned a null output buffer"));
        }
        // SAFETY: on success DPAPI allocated `output.pb_data` with LocalAlloc
        // and reported its byte length in `output.cb_data`; the buffer is valid
        // for exactly that many bytes until the LocalFree call below.
        let bytes = unsafe {
            if output.cb_data == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(output.pb_data, output.cb_data as usize).to_vec()
            }
        };
        // SAFETY: `output.pb_data` is the LocalAlloc'd pointer returned by
        // DPAPI. LocalFree releases it exactly once and is called after the
        // copy above; its return value (null on success) is ignored.
        unsafe {
            let _ = LocalFree(output.pb_data.cast::<c_void>());
        }
        Ok(bytes)
    }

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        let mut input = plain.to_vec();
        let cb_data = u32::try_from(input.len()).map_err(|_| "secret is too large to protect".to_string())?;
        let in_blob = DataBlob { cb_data, pb_data: input.as_mut_ptr() };
        let mut out = DataBlob { cb_data: 0, pb_data: ptr::null_mut() };
        // SAFETY: `in_blob` points at `input`, which is alive and not moved for
        // the duration of this synchronous call. Optional parameters are null
        // (no description, no entropy, no prompt struct so the call cannot
        // block on a dialog; default current-user scope). `out` is a valid,
        // distinct DATA_BLOB that DPAPI fills on success; `pv_reserved` is null
        // as required by the API.
        let ok = unsafe { CryptProtectData(&in_blob, ptr::null(), ptr::null(), ptr::null_mut(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("CryptProtectData failed: {err}"));
        }
        take_output(out, "CryptProtectData")
    }

    pub fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
        let mut input = cipher.to_vec();
        let cb_data = u32::try_from(input.len()).map_err(|_| "protected secret is too large".to_string())?;
        let in_blob = DataBlob { cb_data, pb_data: input.as_mut_ptr() };
        let mut out = DataBlob { cb_data: 0, pb_data: ptr::null_mut() };
        // SAFETY: `in_blob` points at `input`, which is alive and not moved for
        // the duration of this synchronous call. The description output pointer
        // is null (not requested), optional entropy/reserved/prompt are null
        // (no prompt UI), and `out` is a valid, distinct DATA_BLOB that DPAPI
        // fills on success.
        let ok = unsafe { CryptUnprotectData(&in_blob, ptr::null_mut(), ptr::null(), ptr::null_mut(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("CryptUnprotectData failed: {err}"));
        }
        take_output(out, "CryptUnprotectData")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_secret_stays_empty() {
        assert_eq!(protect_secret("").unwrap(), "");
        assert_eq!(unprotect_secret("").unwrap(), "");
        assert!(!is_protected(""));
    }

    #[test]
    fn legacy_plaintext_passes_through_unchanged() {
        for plain in ["sk-plain-legacy-key", "short", "with spaces and 中文"] {
            assert!(!is_protected(plain), "{plain:?}");
            assert_eq!(unprotect_secret(plain).unwrap(), plain);
        }
    }

    #[test]
    fn is_protected_detects_only_the_v1_prefix() {
        assert_eq!(PROTECTED_PREFIX, "dpapi:v1:");
        assert!(is_protected("dpapi:v1:"));
        assert!(is_protected("dpapi:v1:deadbeef"));
        assert!(!is_protected("dpapi:v2:deadbeef"));
        assert!(!is_protected("dpapi:v1"));
        assert!(!is_protected("xdpapi:v1:deadbeef"));
        assert!(!is_protected("dpapi:"));
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trips_a_secret() {
        for plain in ["sk-roundtrip-1234567890abcdef", "unicode-秘密-🔐", "x"] {
            let stored = protect_secret(plain).unwrap();
            assert!(stored.starts_with(PROTECTED_PREFIX), "{stored}");
            assert_ne!(stored, plain);
            assert!(!stored.contains(plain), "ciphertext must not embed the plaintext");
            assert!(is_protected(&stored));
            assert_eq!(unprotect_secret(&stored).unwrap(), plain, "round trip for {plain:?}");
            // Payload is lowercase hex.
            let hex = stored.strip_prefix(PROTECTED_PREFIX).unwrap();
            assert!(!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{hex}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn tampered_or_malformed_protected_secrets_error() {
        // Invalid hex, odd length, and empty payload.
        assert!(unprotect_secret("dpapi:v1:zz").is_err());
        assert!(unprotect_secret("dpapi:v1:abc").is_err());
        assert!(unprotect_secret("dpapi:v1:").is_err());
        // Valid hex, but not a DPAPI blob.
        assert!(unprotect_secret("dpapi:v1:deadbeef").is_err());
        // Flip bytes in an otherwise valid ciphertext: DPAPI's integrity check
        // must reject it instead of returning garbage.
        let stored = protect_secret("sk-tamper-check-0001").unwrap();
        let hex = stored.strip_prefix(PROTECTED_PREFIX).unwrap();
        let original = hex_decode(hex).unwrap();
        for pos in [0, original.len() / 2, original.len() - 1] {
            let mut bytes = original.clone();
            bytes[pos] ^= 0x01;
            let tampered = format!("{PROTECTED_PREFIX}{}", hex_encode(&bytes));
            assert!(unprotect_secret(&tampered).is_err(), "tampered ciphertext (byte {pos}) must not decrypt");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn protected_secret_is_rejected_off_windows_with_clear_error() {
        let err = unprotect_secret("dpapi:v1:deadbeef").unwrap_err();
        assert!(err.contains("Windows"), "error should explain Windows origin: {err}");
        assert!(err.contains("dpapi:v1:"), "{err}");
        assert!(unprotect_secret("dpapi:v1:zz").is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_protect_leaves_plaintext_unchanged() {
        assert_eq!(protect_secret("sk-plain").unwrap(), "sk-plain");
        assert_eq!(protect_secret("").unwrap(), "");
    }

    #[test]
    fn hex_round_trips_and_rejects_malformed_input() {
        assert_eq!(hex_encode(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        assert_eq!(hex_decode("000fa5ff").unwrap(), vec![0x00, 0x0f, 0xa5, 0xff]);
        assert_eq!(hex_decode("").unwrap(), Vec::<u8>::new());
        assert!(hex_decode("0").is_err());
        assert!(hex_decode("zz").is_err());
        assert!(hex_decode("0g").is_err());
        assert!(hex_decode("00 11").is_err());
    }
}
