use rand::TryRng;
use rand::rngs::SysRng;
use subtle::ConstantTimeEq;

use crate::IpcError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthReject {
    Forbidden403,
    Unauthorized401,
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn generate_ephemeral_token() -> Result<String, IpcError> {
    let mut bytes = [0u8; 32];
    SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|e| IpcError::RngFailure(e.to_string()))?;
    Ok(encode_hex_lower(&bytes))
}

pub fn is_valid_hex_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn validate_upgrade_headers(
    origin: Option<&str>,
    authorization: Option<&str>,
    expected_token: &str,
) -> Result<(), AuthReject> {
    // 1. CSWSH protection: any Origin header (even empty) -> 403 Forbidden.
    if origin.is_some() {
        return Err(AuthReject::Forbidden403);
    }

    // 2. Fail closed if server token itself is invalid/empty.
    if !is_valid_hex_token(expected_token) {
        return Err(AuthReject::Unauthorized401);
    }

    // 3. Require Authorization: Bearer <token>.
    let auth_raw = authorization.ok_or(AuthReject::Unauthorized401)?;
    let trimmed = auth_raw.trim_matches(|c| c == ' ' || c == '\t');
    let (scheme, provided) = trimmed.split_once(' ').ok_or(AuthReject::Unauthorized401)?;
    if !scheme.eq_ignore_ascii_case("Bearer") {
        return Err(AuthReject::Unauthorized401);
    }

    let ok: bool = expected_token.as_bytes().ct_eq(provided.as_bytes()).into();
    if ok {
        Ok(())
    } else {
        Err(AuthReject::Unauthorized401)
    }
}
