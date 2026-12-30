use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::http::header::CACHE_CONTROL;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde_json::{json, Value};
use zanshin_backend::error::AppError;
use zanshin_backend::google::{GoogleJwksVerifier, GoogleTokenVerifier};

const AUDIENCE: &str = "web-client.apps.googleusercontent.com";
const TEST_KID: &str = "test-key-1";

// Test-only RSA key pair generated for this repository. It is not used anywhere
// in production and does not correspond to any real Google key.
const TEST_N: &str = "t82Yymv6WTi2Orx1RRCPZdIiKr_ody1rL8QDQH8ZhSGogc673WGwOYwKBXUMCgaGN0S65p21tbBsMQMmICQS7UPDgqES384QMbAlA8WfgUVoozB-yim8A4j_4TalREiYFs60gbo-5Xy4lbia4SIHwdXZYmMxhFBsOhqWLlGst2RCxKzbr4VPydFsMAy9nGWo9Ki_GvT5hX8xMQPSKPQV3HMoaUBrmZy_43mrjqvPxxaY1wMK8CgFMrf0V36A3yhGmqv8soULHW8dnOs_EAn4K8b5F4r6S_wQurn5BmD0W9ku6BWz6qxp2z8nuxWzOcEci3kMFmGrCnG9eCCDFR6eIQ";
const TEST_E: &str = "AQAB";

const TEST_PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQC3zZjKa/pZOLY6\n\
vHVFEI9l0iIqv+h3LWsvxANAfxmFIaiBzrvdYbA5jAoFdQwKBoY3RLrmnbW1sGwx\n\
AyYgJBLtQ8OCoRLfzhAxsCUDxZ+BRWijMH7KKbwDiP/hNqVESJgWzrSBuj7lfLiV\n\
uJrhIgfB1dliYzGEUGw6GpYuUay3ZELErNuvhU/J0WwwDL2cZaj0qL8a9PmFfzEx\n\
A9Io9BXccyhpQGuZnL/jeauOq8/HFpjXAwrwKAUyt/RXfoDfKEaaq/yyhQsdbx2c\n\
6z8QCfgrxvkXivpL/BC6ufkGYPRb2S7oFbPqrGnbPye7FbM5wRyLeQwWYasKcb14\n\
IIMVHp4hAgMBAAECggEAEZ011bw4TyGUsRdLY7V9EIRtOsyOUhF7sqWlrCIiB3Sc\n\
yefOcB5C/ZjSgwhfAXzzkstW3+/gMIu6Ko5DMpRSbgNu8o9OGD2OprxbJ7viF8jX\n\
iMAGfog2WN5hqysJ9nvAe3sOqFn5WhO0OsDosseIl8ZPIVMhNS1h2cWfe8ve8eoT\n\
bjAaLhHFHN9MbV/sZlZ/64qCI7mWQNKlo/f62EPWiGUoQXWtaR8CPS3aJdhlb7lY\n\
fBxflOdLHi5ZCCOf/HA6h6BL4VnKDLFwVjZFH30rHmHGMRXmzcPG61du82BUM9IK\n\
TxGrzig3r7a1Yjev2Z5HOojDGXQ+M73W/kwyuUDuqwKBgQD0gbw4APRwOaxxeMyX\n\
uDLc4qmqTCveK83hVjb2oadxQbRPCqwCv+lpOrlFhTj/u9faWOsb83OuU7G0bOV+\n\
BUWBpR1V+xIfabgTrrvpbsLzqIA5bM5mIGNdBCQmblqAeGQPfVvRCcmWIqXXtbia\n\
CzV51Qg4RV+dv8pFgMRcVeGCiwKBgQDAcWLL0xcCtrVC6sIfuc+dauY1rAxC+Uv2\n\
AzW+UC7VoWwt8aYA1hiyV/WZTmoZRC1E/EusAWBuiLbWoYwlWlC0DJ1doD+6letL\n\
FLMkZoIoVvkynnGAWoeTKSFBIBMGNveSxC1Y3lExrZ44ZyWJytF3L/2cWie1c71Z\n\
BeIsRamTgwKBgQCKfeWfjyLlYjWDvFmeYk4lARn7BNQgLo2Z4hyVy/Cs3PuFfdT6\n\
ZbuOyB1i/FfRupND8POSzG2sw2k3eirvG4tIKL8aEXEta9NBCssTKJKyMrIWVMP/\n\
4r6FVDApuH34oLiEcYwNNk8BhDSNnzelwU2T6Y+TV/AVySmH/qy6ZEasiwKBgFd+\n\
9gFgD1U/hvhOzkYocDnNUa/Tcpu8xwmqefP2duTQiOP2u5gjv4TOsy6p1Vl5gu+b\n\
mjgxRAvdguvg9VxCTPEfzyizZGZMJXe0iKKjLMh0isa1/TrzbjK9f44hrCSmNzf2\n\
k/uU0Ou6WXahhxK4MTZ0jmVZJDa+0bc5EpU4cxpLAoGBAMoWXW9eb1Hl9dfKK9yc\n\
lo1M39YkQD/PtBAOkZT7GDb8tuFLSbE7Rr6lkRQC3p3tt9NfVZT35xedFPfUIm/s\n\
gJBM6ro+pXkFbdhZv3HNo3MSqEG41Xo/44z/y7KZe/VYX+/JmxSZmIpNbyknANZ9\n\
oXiJKMW1ktisAjp8wy3HGZb2\n\
-----END PRIVATE KEY-----\n";

fn test_jwks() -> Value {
    json!({
        "keys": [{
            "kty": "RSA",
            "kid": TEST_KID,
            "use": "sig",
            "alg": "RS256",
            "n": TEST_N,
            "e": TEST_E
        }]
    })
}

async fn start_jwks_server(jwks: Value) -> (String, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let hits = counter.clone();
    let app = Router::new().route(
        "/certs",
        get(move || {
            let jwks = jwks.clone();
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                ([(CACHE_CONTROL, "public, max-age=3600")], Json(jwks))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/certs"), counter)
}

fn valid_claims() -> Value {
    let now = Utc::now().timestamp();
    json!({
        "iss": "https://accounts.google.com",
        "aud": AUDIENCE,
        "sub": "google-sub-123",
        "email": "user@example.com",
        "email_verified": true,
        "name": "Test User",
        "picture": "https://example.com/avatar.png",
        "iat": now,
        "exp": now + 3600
    })
}

fn sign_rs256(claims: &Value, kid: &str) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.to_string());
    encode(
        &header,
        claims,
        &EncodingKey::from_rsa_pem(TEST_PRIVATE_KEY.as_bytes()).unwrap(),
    )
    .unwrap()
}

fn error_code(error: &AppError) -> &str {
    match error {
        AppError::Api { code, .. } => code,
        AppError::Internal(_) => "internal_error",
    }
}

async fn verifier(jwks_uri: &str, audiences: Vec<&str>) -> GoogleJwksVerifier {
    GoogleJwksVerifier::new(
        jwks_uri,
        audiences.into_iter().map(ToOwned::to_owned).collect(),
        30,
    )
    .unwrap()
}

#[tokio::test]
async fn verifies_real_rs256_signature_and_caches_jwks() {
    let (uri, hits) = start_jwks_server(test_jwks()).await;
    let verifier = verifier(&uri, vec![AUDIENCE]).await;
    let token = sign_rs256(&valid_claims(), TEST_KID);

    let identity = verifier.verify(&token).await.unwrap();
    assert_eq!(identity.sub, "google-sub-123");
    assert_eq!(identity.email, "user@example.com");
    assert_eq!(identity.name.as_deref(), Some("Test User"));
    assert_eq!(
        identity.picture.as_deref(),
        Some("https://example.com/avatar.png")
    );
    assert!(identity.email_verified);

    // A second verification must reuse the cached keys instead of refetching.
    verifier.verify(&token).await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rejects_wrong_issuer_audience_signature_algorithm_and_expiry() {
    let (uri, _) = start_jwks_server(test_jwks()).await;
    let verifier = verifier(&uri, vec![AUDIENCE]).await;

    let mut wrong_audience = valid_claims();
    wrong_audience["aud"] = json!("some-other-client.apps.googleusercontent.com");
    let error = verifier
        .verify(&sign_rs256(&wrong_audience, TEST_KID))
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "invalid_google_token");

    let mut wrong_issuer = valid_claims();
    wrong_issuer["iss"] = json!("https://accounts.google.com.evil.example");
    let error = verifier
        .verify(&sign_rs256(&wrong_issuer, TEST_KID))
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "invalid_google_token");

    let mut expired = valid_claims();
    let now = Utc::now().timestamp();
    expired["iat"] = json!(now - 7200);
    expired["exp"] = json!(now - 3600);
    let error = verifier
        .verify(&sign_rs256(&expired, TEST_KID))
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "google_token_expired");

    // Tamper with one character of the signature while keeping a valid header.
    let valid = sign_rs256(&valid_claims(), TEST_KID);
    let mut parts: Vec<String> = valid.split('.').map(ToOwned::to_owned).collect();
    let replacement = if parts[2].starts_with('A') { 'B' } else { 'A' };
    parts[2].replace_range(0..1, &replacement.to_string());
    let tampered = parts.join(".");
    let error = verifier.verify(&tampered).await.unwrap_err();
    assert_eq!(error_code(&error), "invalid_google_token");

    // An HS256 token (even with the right claims) must never be accepted for RS256.
    let mut hs_header = Header::new(Algorithm::HS256);
    hs_header.kid = Some(TEST_KID.to_string());
    let hs_token = encode(
        &hs_header,
        &valid_claims(),
        &EncodingKey::from_secret(b"attacker-controlled-secret"),
    )
    .unwrap();
    let error = verifier.verify(&hs_token).await.unwrap_err();
    assert_eq!(error_code(&error), "invalid_google_token");
}

#[tokio::test]
async fn rejects_unverified_email_and_unknown_key_id() {
    let (uri, _) = start_jwks_server(test_jwks()).await;
    let verifier = verifier(&uri, vec![AUDIENCE, "second-audience"]).await;

    let mut unverified = valid_claims();
    unverified["email_verified"] = json!(false);
    let error = verifier
        .verify(&sign_rs256(&unverified, TEST_KID))
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "google_email_not_verified");

    // Accepts any configured audience, including the second one.
    let mut second_audience = valid_claims();
    second_audience["aud"] = json!("second-audience");
    assert!(verifier
        .verify(&sign_rs256(&second_audience, TEST_KID))
        .await
        .is_ok());

    // Unknown kid triggers a forced refresh and still fails safely.
    let error = verifier
        .verify(&sign_rs256(&valid_claims(), "unknown-key-id"))
        .await
        .unwrap_err();
    assert_eq!(error_code(&error), "invalid_google_token");

    // String "true" is accepted for email_verified as Google sometimes emits it.
    let mut string_verified = valid_claims();
    string_verified["email_verified"] = json!("true");
    assert!(verifier
        .verify(&sign_rs256(&string_verified, TEST_KID))
        .await
        .is_ok());

    // Garbage and oversized tokens are rejected without touching JWKS.
    let error = verifier.verify("not-a-jwt").await.unwrap_err();
    assert_eq!(error_code(&error), "invalid_google_token");
    let error = verifier.verify(&"a".repeat(20_000)).await.unwrap_err();
    assert_eq!(error_code(&error), "invalid_google_token");
}
