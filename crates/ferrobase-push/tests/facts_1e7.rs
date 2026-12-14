//! Fact B3 of part 1e-7: the test keys sign and verify with `jsonwebtoken` (rust_crypto, no `use_pem`).
use data_encoding::BASE64;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use rsa::pkcs1::{EncodeRsaPrivateKey, EncodeRsaPublicKey};
use rsa::pkcs8::DecodePrivateKey;
use serde_json::{Value, json};

const P256: &str = include_str!("fixtures/test-only-p256.pem");
const RSA: &str = include_str!("fixtures/test-only-rsa-2048.pem");

/// The DER bytes of a PEM text of one private key (the model of fact F8).
fn der_of(pem: &str) -> Vec<u8> {
    let body: String = pem.lines().filter(|line| !line.starts_with("-----")).collect();
    BASE64.decode(body.as_bytes()).expect("the fixture is base64")
}

fn claims() -> Value {
    json!({"iss": "TEAMID1234", "iat": 1_700_000_000_i64, "exp": 4_000_000_000_i64})
}

fn validation(algorithm: Algorithm) -> Validation {
    let mut validation = Validation::new(algorithm);
    validation.set_required_spec_claims::<&str>(&[]);
    validation.validate_exp = false;
    validation
}

#[test]
fn b3_es256_and_rs256_with_the_test_keys() {
    // ES256: the PKCS #8 DER signs; the SEC1 point (`04 || X || Y`) is the public key of `p256`.
    let ec_der = der_of(P256);
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some("KEYID12345".to_string());
    let first = jsonwebtoken::encode(&header, &claims(), &EncodingKey::from_ec_der(&ec_der)).expect("ES256 signs");
    let second = jsonwebtoken::encode(&header, &claims(), &EncodingKey::from_ec_der(&ec_der)).expect("ES256 signs");
    println!("B3 es256 deterministic (RFC 6979): {}", first == second);
    assert_eq!(first, second, "ES256 with the same input gives the same text");
    let secret = p256::SecretKey::from_pkcs8_der(&ec_der).expect("the fixture is PKCS #8 EC P-256");
    let point = secret.public_key().to_sec1_bytes();
    assert_eq!(point[0], 0x04, "an uncompressed SEC1 point");
    let decoded = jsonwebtoken::decode::<Value>(&first, &DecodingKey::from_ec_der(&point), &validation(Algorithm::ES256))
        .expect("ES256 verifies with the SEC1 point");
    assert_eq!(decoded.claims, claims());
    assert_eq!(decoded.header.kid.as_deref(), Some("KEYID12345"));
    assert!(
        jsonwebtoken::decode::<Value>(
            &first,
            &DecodingKey::from_ec_der(&[&[0x04][..], &[0_u8; 64][..]].concat()),
            &validation(Algorithm::ES256)
        )
        .is_err()
    );

    // RS256: PKCS #8 DER to PKCS #1 DER with `rsa`.
    let key = rsa::PrivateKey::from_pkcs8_der(&der_of(RSA)).expect("the RSA fixture is PKCS #8");
    let private = key.to_pkcs1_der().expect("PKCS #1 private");
    let public = key.to_public_key().to_pkcs1_der().expect("PKCS #1 public");
    let token = jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims(), &EncodingKey::from_rsa_der(private.as_bytes()))
        .expect("RS256 signs");
    let decoded = jsonwebtoken::decode::<Value>(&token, &DecodingKey::from_rsa_der(public.as_bytes()), &validation(Algorithm::RS256))
        .expect("RS256 verifies");
    assert_eq!(decoded.claims, claims());
    println!("B3 rs256 sign and verify: true");
}
