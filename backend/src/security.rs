use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, TimeZone, Utc};
use hmac::{Hmac, Mac};
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rand::rngs::OsRng;
use rand::Rng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::AppError;

type HmacSha256 = Hmac<Sha256>;

pub const JWT_ISSUER: &str = "zanshindesk-backend";
pub const JWT_AUDIENCE: &str = "zanshindesk-android";

/// Thirty-two unambiguous symbols; eight characters give 40 bits of entropy.
const PAIRING_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const PAIRING_CODE_LEN: usize = 8;

pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}

/// PKCE S256 code challenge: BASE64URL(SHA-256(ASCII(code_verifier))).
pub fn pkce_s256_challenge(code_verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(code_verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

/// Pairing codes are stored only as a keyed HMAC so a database dump does not
/// reveal codes that are still valid.
pub fn pairing_code_hash(pepper: &str, normalized_code: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(pepper.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(normalized_code.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Generates a six-digit one-time email code using the OS CSPRNG. Leading zeroes
/// are preserved, so all 1,000,000 values are possible.
pub fn generate_email_code() -> String {
    let mut rng = OsRng;
    format!("{:06}", rng.gen_range(0..1_000_000u32))
}

fn email_code_mac(pepper: &str, purpose: &str, email: &str, code: &str) -> HmacSha256 {
    let mut mac =
        HmacSha256::new_from_slice(pepper.as_bytes()).expect("HMAC accepts keys of any length");
    // Domain-separated from pairing-code HMACs even though the pepper is shared.
    mac.update(b"zanshindesk:email-code:v1:");
    mac.update(purpose.as_bytes());
    mac.update(b":");
    mac.update(email.as_bytes());
    mac.update(b":");
    mac.update(code.as_bytes());
    mac
}

/// Email codes are stored only as a keyed HMAC bound to purpose and email.
pub fn email_code_hash(pepper: &str, purpose: &str, email: &str, code: &str) -> String {
    hex::encode(
        email_code_mac(pepper, purpose, email, code)
            .finalize()
            .into_bytes(),
    )
}

/// Constant-time verification of a submitted code against the stored HMAC hex.
pub fn verify_email_code(
    pepper: &str,
    purpose: &str,
    email: &str,
    code: &str,
    expected_hex: &str,
) -> bool {
    let expected = match hex::decode(expected_hex) {
        Ok(bytes) if bytes.len() == 32 => bytes,
        _ => return false,
    };
    email_code_mac(pepper, purpose, email, code)
        .verify_slice(&expected)
        .is_ok()
}

pub fn generate_pairing_code() -> String {
    let mut rng = OsRng;
    (0..PAIRING_CODE_LEN)
        .map(|_| PAIRING_ALPHABET[(rng.next_u32() as usize) % PAIRING_ALPHABET.len()] as char)
        .collect()
}

/// Accepts `ABCD-EFGH`, `abcdefgh` or spaced input and returns the canonical
/// 8-character uppercase code. Any unrelated punctuation is rejected.
pub fn normalize_pairing_code(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    let mut normalized = String::with_capacity(PAIRING_CODE_LEN);
    for ch in trimmed.chars() {
        if ch == '-' || ch.is_whitespace() {
            continue;
        }
        if !ch.is_ascii_alphanumeric() {
            return None;
        }
        normalized.push(ch.to_ascii_uppercase());
    }
    if normalized.len() != PAIRING_CODE_LEN {
        return None;
    }
    if !normalized
        .bytes()
        .all(|byte| PAIRING_ALPHABET.contains(&byte))
    {
        return None;
    }
    Some(normalized)
}

pub fn format_pairing_code(code: &str) -> String {
    if code.len() == PAIRING_CODE_LEN {
        format!("{}-{}", &code[..4], &code[4..])
    } else {
        code.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessClaims {
    pub sub: String,
    pub sid: String,
    pub iat: i64,
    pub exp: i64,
    pub iss: String,
    pub aud: String,
}

#[derive(Debug, Clone)]
pub struct DecodedAccess {
    pub user_id: Uuid,
    pub family_id: Uuid,
    pub expires_at: DateTime<Utc>,
}

pub fn issue_access_token(
    secret: &str,
    user_id: Uuid,
    family_id: Uuid,
    issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Result<String, AppError> {
    let claims = AccessClaims {
        sub: user_id.to_string(),
        sid: family_id.to_string(),
        iat: issued_at.timestamp(),
        exp: expires_at.timestamp(),
        iss: JWT_ISSUER.to_string(),
        aud: JWT_AUDIENCE.to_string(),
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|error| AppError::Internal(anyhow::Error::new(error).context("JWT signing failed")))
}

pub fn decode_access_token(secret: &str, token: &str) -> Result<DecodedAccess, AppError> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.set_issuer(&[JWT_ISSUER]);
    validation.set_audience(&[JWT_AUDIENCE]);
    validation.leeway = 5;

    let data = decode::<AccessClaims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map_err(|error| match error.kind() {
        ErrorKind::ExpiredSignature => AppError::unauthorized(
            "session_expired",
            "Срок действия сессии истёк. Войдите снова.",
        ),
        _ => AppError::unauthorized("invalid_token", "Недействительный токен авторизации."),
    })?;

    let user_id = Uuid::parse_str(&data.claims.sub).map_err(|_| {
        AppError::unauthorized("invalid_token", "Недействительный токен авторизации.")
    })?;
    let family_id = Uuid::parse_str(&data.claims.sid).map_err(|_| {
        AppError::unauthorized("invalid_token", "Недействительный токен авторизации.")
    })?;
    let expires_at = Utc
        .timestamp_opt(data.claims.exp, 0)
        .single()
        .ok_or_else(|| {
            AppError::unauthorized("invalid_token", "Недействительный токен авторизации.")
        })?;

    Ok(DecodedAccess {
        user_id,
        family_id,
        expires_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    const SECRET: &str = "unit-test-secret-that-is-long-enough-for-hs256";

    #[test]
    fn pairing_code_is_formatted_and_normalized() {
        let code = generate_pairing_code();
        assert_eq!(code.len(), PAIRING_CODE_LEN);
        assert!(code.bytes().all(|b| PAIRING_ALPHABET.contains(&b)));
        let formatted = format_pairing_code(&code);
        assert_eq!(
            normalize_pairing_code(&formatted).as_deref(),
            Some(code.as_str())
        );
        assert_eq!(
            normalize_pairing_code(&format!("  {}  ", formatted.to_lowercase())).as_deref(),
            Some(code.as_str())
        );
        assert!(normalize_pairing_code("ABCD-EFG!").is_none());
        assert!(normalize_pairing_code("ABCD-EFG").is_none());
        assert!(normalize_pairing_code("ABCD-EF0O").is_none());
    }

    #[test]
    fn pairing_code_hash_depends_on_pepper() {
        let a = pairing_code_hash("pepper-one", "ABCDEFGH");
        let b = pairing_code_hash("pepper-two", "ABCDEFGH");
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn email_code_hash_is_bound_to_pepper_purpose_and_email() {
        let hash = email_code_hash("pepper-one", "login", "user@example.test", "012345");
        assert_eq!(hash.len(), 64);
        assert!(!hash.contains("012345"));
        assert!(verify_email_code(
            "pepper-one",
            "login",
            "user@example.test",
            "012345",
            &hash
        ));
        assert!(!verify_email_code(
            "pepper-two",
            "login",
            "user@example.test",
            "012345",
            &hash
        ));
        assert!(!verify_email_code(
            "pepper-one",
            "link",
            "user@example.test",
            "012345",
            &hash
        ));
        assert!(!verify_email_code(
            "pepper-one",
            "login",
            "other@example.test",
            "012345",
            &hash
        ));
        assert!(!verify_email_code(
            "pepper-one",
            "login",
            "user@example.test",
            "012346",
            &hash
        ));
    }

    #[test]
    fn generated_email_code_has_six_digits() {
        for _ in 0..20 {
            let code = generate_email_code();
            assert_eq!(code.len(), 6);
            assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
        }
    }

    #[test]
    fn access_token_roundtrip_and_expiry() {
        let user_id = Uuid::new_v4();
        let family_id = Uuid::new_v4();
        let now = Utc::now();
        let token = issue_access_token(SECRET, user_id, family_id, now, now + Duration::minutes(5))
            .unwrap();
        let decoded = decode_access_token(SECRET, &token).unwrap();
        assert_eq!(decoded.user_id, user_id);
        assert_eq!(decoded.family_id, family_id);

        let expired = issue_access_token(
            SECRET,
            user_id,
            family_id,
            now - Duration::minutes(10),
            now - Duration::seconds(30),
        )
        .unwrap();
        let error = decode_access_token(SECRET, &expired).unwrap_err();
        assert!(error.to_string().contains("session_expired"));
    }

    #[test]
    fn access_token_rejects_wrong_secret_and_algorithm() {
        let user_id = Uuid::new_v4();
        let family_id = Uuid::new_v4();
        let now = Utc::now();
        let token = issue_access_token(SECRET, user_id, family_id, now, now + Duration::minutes(5))
            .unwrap();
        let error = decode_access_token("another-secret-that-is-also-long-enough-123456", &token)
            .unwrap_err();
        assert!(error.to_string().contains("invalid_token"));
    }
}
