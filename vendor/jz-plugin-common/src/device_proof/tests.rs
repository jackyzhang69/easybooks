use super::*;
use crate::identity::AuthMode;
use crate::test_env;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::VerifyingKey;
use std::sync::Mutex;

const ANYWRITE: PluginIdentity = PluginIdentity {
    plugin_id: "anywrite",
    aud: Some("anywrite"),
    auth_mode: AuthMode::Exchange,
    product_scopes: &["read", "write"],
};

/// The in-memory store exists only in tests.
#[derive(Default)]
struct MemoryStore(Mutex<Option<Vec<u8>>>);

impl KeyStore for MemoryStore {
    fn get(&self) -> Result<Option<Vec<u8>>, DeviceProofError> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn set(&self, pkcs8: &[u8]) -> Result<(), DeviceProofError> {
        *self.0.lock().unwrap() = Some(pkcs8.to_vec());
        Ok(())
    }
}

struct BrokenStore;

impl KeyStore for BrokenStore {
    fn get(&self) -> Result<Option<Vec<u8>>, DeviceProofError> {
        Err(DeviceProofError::KeyUnavailable("locked".into()))
    }
    fn set(&self, _: &[u8]) -> Result<(), DeviceProofError> {
        Err(DeviceProofError::KeyUnavailable("locked".into()))
    }
}

fn test_key() -> DeviceKey {
    DeviceKey::load_or_create_in(&MemoryStore::default()).unwrap()
}

fn b64(part: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(part).unwrap()
}

fn split(proof: &str) -> (Value, Value, Vec<u8>, String) {
    let parts: Vec<&str> = proof.split('.').collect();
    assert_eq!(parts.len(), 3);
    (
        serde_json::from_slice(&b64(parts[0])).unwrap(),
        serde_json::from_slice(&b64(parts[1])).unwrap(),
        b64(parts[2]),
        format!("{}.{}", parts[0], parts[1]),
    )
}

fn verify(proof: &str) -> (Value, Value) {
    let (header, claims, signature, input) = split(proof);
    let jwk = &header["jwk"];
    let mut point = vec![0x04];
    point.extend(b64(jwk["x"].as_str().unwrap()));
    point.extend(b64(jwk["y"].as_str().unwrap()));
    let verifying = VerifyingKey::from_sec1_bytes(&point).unwrap();
    assert_eq!(signature.len(), 64, "ES256 signature must be R||S");
    verifying
        .verify(
            input.as_bytes(),
            &Signature::from_slice(&signature).unwrap(),
        )
        .expect("proof signature verifies with the embedded jwk");
    (header, claims)
}

#[test]
fn key_is_created_once_and_reloaded() {
    let store = MemoryStore::default();
    let first = DeviceKey::load_or_create_in(&store).unwrap();
    let second = DeviceKey::load_or_create_in(&store).unwrap();
    assert_eq!(first.jkt(), second.jkt());
    let other = DeviceKey::load_or_create_in(&MemoryStore::default()).unwrap();
    assert_ne!(first.jkt(), other.jkt());
    assert!(!format!("{first:?}").contains("signing"));
}

#[test]
fn rotate_replaces_the_stored_key_and_discards_the_old_one() {
    let store = MemoryStore::default();
    let old = DeviceKey::load_or_create_in(&store).unwrap();
    let fresh = DeviceKey::rotate_in(&store).unwrap();
    assert_ne!(old.jkt(), fresh.jkt());
    // The store now yields the new key on every later load.
    let reloaded = DeviceKey::load_or_create_in(&store).unwrap();
    assert_eq!(reloaded.jkt(), fresh.jkt());
    // Rotating an empty store just creates a key.
    let empty = MemoryStore::default();
    let created = DeviceKey::rotate_in(&empty).unwrap();
    assert_eq!(
        DeviceKey::load_or_create_in(&empty).unwrap().jkt(),
        created.jkt()
    );
}

#[test]
fn rotate_never_falls_back_when_the_store_is_unavailable() {
    let err = DeviceKey::rotate_in(&BrokenStore).unwrap_err();
    assert_eq!(err.code(), "device_key_unavailable");
}

#[test]
fn unavailable_or_corrupt_store_stops_with_device_key_unavailable() {
    let err = DeviceKey::load_or_create_in(&BrokenStore).unwrap_err();
    assert_eq!(err.code(), "device_key_unavailable");
    let corrupt = MemoryStore::default();
    corrupt.set(b"not pkcs8").unwrap();
    let err = DeviceKey::load_or_create_in(&corrupt).unwrap_err();
    assert_eq!(err.code(), "device_key_unavailable");
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[test]
fn unsupported_platform_never_falls_back_to_a_file_or_memory() {
    let err = DeviceKey::load_or_create().unwrap_err();
    assert!(matches!(err, DeviceProofError::KeyUnavailable(_)));
}

#[test]
fn jwk_and_thumbprint_follow_rfc_7638() {
    let key = test_key();
    let jwk = key.public_jwk();
    let members: Vec<&str> = jwk
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(members.len(), 4);
    for member in ["kty", "crv", "x", "y"] {
        assert!(members.contains(&member));
    }
    assert!(jwk.get("d").is_none());
    let canonical = format!(
        r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
        jwk["x"].as_str().unwrap(),
        jwk["y"].as_str().unwrap()
    );
    assert_eq!(
        key.jkt(),
        URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
    );
    assert_eq!(key.jkt().len(), 43);
}

#[test]
fn proof_has_the_dpop_shape_and_a_valid_signature() {
    let key = test_key();
    let proof = key.proof(
        "POST",
        "https://account.example/v1/x",
        Some("the.access.token"),
    );
    let (header, claims) = verify(&proof);
    assert_eq!(header["typ"], "dpop+jwt");
    assert_eq!(header["alg"], "ES256");
    assert_eq!(claims["htm"], "POST");
    assert_eq!(claims["htu"], "https://account.example/v1/x");
    let now = unix_now() as i64;
    assert!((claims["iat"].as_i64().unwrap() - now).abs() <= 2);
    assert_eq!(
        claims["ath"],
        URL_SAFE_NO_PAD.encode(Sha256::digest(b"the.access.token"))
    );
    // no access token => no ath (the exchange credential is the jz_ token).
    let (_, claims) = verify(&key.proof("POST", "https://account.example/v1/x", None));
    assert!(claims.get("ath").is_none());
}

#[test]
fn every_proof_has_a_fresh_128_bit_jti() {
    let key = test_key();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..64 {
        let (_, claims) = verify(&key.proof("GET", "https://a.example/x", None));
        let jti = claims["jti"].as_str().unwrap().to_owned();
        assert_eq!(b64(&jti).len(), 16);
        assert!(seen.insert(jti));
    }
}

#[test]
fn htu_drops_query_and_fragment() {
    assert_eq!(
        htu_for_url("https://a.example/v1/x?revision=2#frag"),
        "https://a.example/v1/x"
    );
    assert_eq!(
        htu_for_url("https://a.example/v1/x"),
        "https://a.example/v1/x"
    );
}

fn jwt(aud: &str, issuer: &str, jkt: &str) -> String {
    let now = unix_now();
    let claims = json!({
        "aud": aud, "iss": issuer, "iat": now, "exp": now + 120,
        "cnf": { "jkt": jkt }, "scopes": ["read"],
    });
    format!(
        "{}.{}.sig",
        URL_SAFE_NO_PAD.encode(r#"{"alg":"ES256"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

fn exchange_body(token: &str, state: &str) -> String {
    json!({ "access_token": token, "token_type": "Bearer", "expires_in": 120, "device_state": state })
        .to_string()
}

#[test]
fn exchange_sends_the_proof_and_reports_device_state() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let base = server.url();
        let token = jwt("anywrite", &base, &key.jkt());
        let htu = format!("{base}/v1/token/exchange");
        let mock = server
            .mock("POST", "/v1/token/exchange")
            .match_header("authorization", "Bearer jz_test_device")
            .match_request(move |request| {
                let proof = request.header("dpop")[0].to_str().unwrap().to_owned();
                let (_, claims) = verify(&proof);
                claims["htm"] == "POST"
                    && claims["htu"] == htu.as_str()
                    && claims.get("ath").is_none()
            })
            .with_status(200)
            .with_body(exchange_body(&token, "bound"))
            .create();
        let out = exchange(&ANYWRITE, &base, &key).unwrap();
        mock.assert();
        assert_eq!(out.state, DeviceState::Bound);
        assert_eq!(out.token, token);
        assert!(!format!("{out:?}").contains(&token));
    });
}

#[test]
fn exchange_rejects_a_token_for_another_key_or_audience_or_state() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let base = server.url();
        for (token, body_state, want) in [
            (
                jwt("anywrite", &base, "someone-elses-jkt"),
                "bound",
                "malformed_response",
            ),
            (jwt("anyknow", &base, &key.jkt()), "bound", "wrong_audience"),
            (
                jwt("anywrite", "https://other.example", &key.jkt()),
                "bound",
                "malformed_response",
            ),
            (
                jwt("anywrite", &base, &key.jkt()),
                "maybe",
                "malformed_response",
            ),
        ] {
            let mock = server
                .mock("POST", "/v1/token/exchange")
                .with_status(200)
                .with_body(exchange_body(&token, body_state))
                .create();
            let err = exchange(&ANYWRITE, &base, &key).unwrap_err();
            assert_eq!(err.code(), want, "{err}");
            mock.remove();
        }
    });
}

#[test]
fn exchange_without_a_proof_refusal_surfaces_the_server_code() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let mock = server
            .mock("POST", "/v1/token/exchange")
            .with_status(401)
            .with_body(r#"{"error":{"code":"invalid_dpop_proof","message":"no"}}"#)
            .create();
        let err = exchange(&ANYWRITE, &server.url(), &key).unwrap_err();
        mock.assert();
        assert_eq!(err.code(), "invalid_dpop_proof");
    });
}

#[test]
fn fresh_machine_bind_flow() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let base = server.url();
        let bootstrap = jwt("anywrite", &base, &key.jkt());
        let exchange_mock = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(exchange_body(&bootstrap, "unbound"))
            .create();
        let htu = format!("{base}/v1/devices/keys");
        let expect_token = bootstrap.clone();
        let bind_mock = server
            .mock("POST", "/v1/devices/keys")
            .match_header("authorization", format!("DPoP {bootstrap}").as_str())
            .match_request(move |request| {
                let proof = request.header("dpop")[0].to_str().unwrap().to_owned();
                let (_, claims) = verify(&proof);
                let body: Value = serde_json::from_slice(request.body().unwrap()).unwrap();
                claims["htm"] == "POST"
                    && claims["htu"] == htu.as_str()
                    && claims["ath"]
                        == URL_SAFE_NO_PAD
                            .encode(Sha256::digest(expect_token.as_bytes()))
                            .as_str()
                    && body["schema"] == "jz.device-key-bind-v1"
                    && body["product"] == "anywrite"
                    && body["fingerprint"] == "machine-fingerprint"
                    && body["label"] == "Work laptop"
            })
            .with_status(200)
            .with_body(r#"{"schema":"jz.device-key-bind-v1","data":{"state":"bound"}}"#)
            .create();
        let outcome = bind(
            &ANYWRITE,
            &base,
            &key,
            "machine-fingerprint",
            Some("Work laptop"),
        )
        .unwrap();
        assert_eq!(outcome, BindOutcome::Bound);
        exchange_mock.assert();
        bind_mock.assert();
    });
}

#[test]
fn bind_on_an_already_approved_key_is_a_no_op_and_full_account_is_typed() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let base = server.url();
        let token = jwt("anywrite", &base, &key.jkt());
        let bound = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(exchange_body(&token, "bound"))
            .create();
        assert_eq!(
            bind(&ANYWRITE, &base, &key, "fp-123456", None).unwrap(),
            BindOutcome::AlreadyBound
        );
        bound.remove();

        let unbound = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(exchange_body(&token, "unbound"))
            .create();
        let full = server
            .mock("POST", "/v1/devices/keys")
            .with_status(403)
            .with_body(r#"{"error":{"code":"device_limit_reached","message":"full","next_step":"remove one"}}"#)
            .create();
        let err = bind(&ANYWRITE, &base, &key, "fp-123456", None).unwrap_err();
        assert!(
            matches!(&err, DeviceProofError::Refused { status: 403, code } if code == "device_limit_reached")
        );
        unbound.assert();
        full.assert();
    });
}

#[test]
fn product_requests_need_an_approved_key_and_carry_dpop_headers() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let base = server.url();
        let token = jwt("anywrite", &base, &key.jkt());
        let url = format!("{base}/v1/products/anywrite/definitions/search?q=1");

        let unbound = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(exchange_body(&token, "unbound"))
            .create();
        let err = send(&ANYWRITE, &base, &key, "POST", &url, Some(&json!({}))).unwrap_err();
        assert_eq!(err.code(), "device_unapproved");
        unbound.remove();

        let bound = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(exchange_body(&token, "bound"))
            .create();
        let htu = format!("{base}/v1/products/anywrite/definitions/search");
        let product = server
            .mock("POST", "/v1/products/anywrite/definitions/search?q=1")
            .match_header("authorization", format!("DPoP {token}").as_str())
            .match_request(move |request| {
                let proof = request.header("dpop")[0].to_str().unwrap().to_owned();
                let (_, claims) = verify(&proof);
                claims["htu"] == htu.as_str()
                    && claims["htm"] == "POST"
                    && claims.get("ath").is_some()
            })
            .with_status(200)
            .with_body(r#"{"items":[]}"#)
            .create();
        let response = send(&ANYWRITE, &base, &key, "POST", &url, Some(&json!({}))).unwrap();
        assert_eq!(response.status, 200);
        bound.assert();
        product.assert();
    });
}

#[test]
fn revoke_self_posts_a_proof_with_ath() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let base = server.url();
        let token = jwt("anywrite", &base, &key.jkt());
        let _bound = server
            .mock("POST", "/v1/token/exchange")
            .with_status(200)
            .with_body(exchange_body(&token, "bound"))
            .create();
        let revoke = server
            .mock("POST", "/v1/devices/keys/self/revoke")
            .match_header("authorization", format!("DPoP {token}").as_str())
            .with_status(200)
            .with_body(r#"{"data":{"state":"unbound"}}"#)
            .create();
        revoke_self(&ANYWRITE, &base, &key).unwrap();
        revoke.assert();
    });
}

#[test]
fn missing_durable_token_is_not_connected() {
    let _guard = test_env::lock();
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var(crate::home::PLATFORM_HOME_ENV, tmp.path());
    let err = exchange(&ANYWRITE, "http://127.0.0.1:9", &test_key()).unwrap_err();
    assert!(matches!(err, DeviceProofError::NotConnected));
}

// --- Go cross-check -----------------------------------------------------------
//
// ECDSA signing here is deterministic (RFC 6979), so a fixed key, iat and jti
// give a fixed proof. The committed fixture is verified by accountd's own Go
// verifier (accountd/device_proof_test.go: TestDeviceProofRustFixtureVerifies),
// and this test fails if the Rust builder drifts from it.
const FIXTURE_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../accountd/testdata/device_proof_rust_fixture.json"
);

fn fixture_key() -> DeviceKey {
    let signing = SigningKey::from_slice(&[0x11; 32]).unwrap();
    DeviceKey { signing }
}

fn fixture_value() -> Value {
    let key = fixture_key();
    let (iat, token) = (1_800_000_000u64, "fixture.access.token");
    let htu = "https://account.jackyzhang.app/v1/products/anywrite/definitions/search";
    let proof = key.proof_at("POST", htu, Some(token), iat, "rust-fixture-jti-0001");
    json!({
        "comment": "Produced by jz-plugin-common device_proof (fixed key 0x11*32); verified by accountd's Go verifier.",
        "jkt": key.jkt(), "htm": "POST", "htu": htu, "iat": iat,
        "access_token": token, "proof": proof,
    })
}

#[test]
fn committed_fixture_matches_the_rust_builder() {
    let expected = fixture_value();
    if std::env::var_os("JZ_WRITE_DPOP_FIXTURE").is_some() {
        std::fs::create_dir_all(std::path::Path::new(FIXTURE_PATH).parent().unwrap()).unwrap();
        std::fs::write(
            FIXTURE_PATH,
            serde_json::to_string_pretty(&expected).unwrap() + "\n",
        )
        .unwrap();
    }
    let committed: Value =
        serde_json::from_str(&std::fs::read_to_string(FIXTURE_PATH).unwrap()).unwrap();
    assert_eq!(
        committed, expected,
        "regenerate with JZ_WRITE_DPOP_FIXTURE=1"
    );
}

// The exact body accountd emits for a full account (Go: writeError with
// device_limit_reached), through the same excerpt/redaction the HTTP layer applies.
const GO_LIMIT_BODY: &str = r#"{"data":{"bound_count":1,"limit":1,"plan":"free"},"error":{"code":"device_limit_reached","message":"this account has no remaining device seats","next_step":"remove an old computer in Portal -\u003e Account -\u003e Devices, then retry","details":{"bound_count":1,"limit":1,"plan":"free"}}}"#;

#[test]
fn refusal_codes_survive_the_real_accountd_body_and_truncation() {
    let status = |body: &str| HttpError::Status {
        code: 403,
        body_excerpt: http::redact_body_excerpt(body),
    };
    assert_eq!(
        refusal(status(GO_LIMIT_BODY)).code(),
        "device_limit_reached"
    );
    // a body longer than the 512-char excerpt is cut mid-JSON; the code is first.
    let long = GO_LIMIT_BODY.replace("remove an old", &"x".repeat(600));
    assert!(http::redact_body_excerpt(&long).chars().count() <= 513);
    assert_eq!(refusal(status(&long)).code(), "device_limit_reached");
    assert_eq!(
        refusal(status("<html>bad gateway</html>")).code(),
        "http_error"
    );
    assert_eq!(
        refusal(status(r#"{"error":{"code":"Bad Code!"}}"#)).code(),
        "http_error"
    );
}

// --- consumer helpers ---------------------------------------------------------

#[test]
fn request_headers_bind_method_url_and_token() {
    let key = test_key();
    let headers = request_headers(&key, "tok.en.value", "PUT", "https://a.test/v1/x?y=1#z");
    assert_eq!(headers.authorization, "DPoP tok.en.value");
    let (_, claims) = verify(&headers.dpop);
    assert_eq!(claims["htm"], "PUT");
    assert_eq!(claims["htu"], "https://a.test/v1/x");
    let ath = URL_SAFE_NO_PAD.encode(Sha256::digest(b"tok.en.value"));
    assert_eq!(claims["ath"], ath.as_str());
    assert!(!format!("{headers:?}").contains("tok.en.value"));
}

#[test]
fn exchange_candidate_uses_the_supplied_credential_not_the_slot() {
    test_env::with_home("jz_test_device", |_tmp, mut server| {
        let key = test_key();
        let base = server.url();
        let token = jwt("anywrite", &base, &key.jkt());
        let mock = server
            .mock("POST", "/v1/token/exchange")
            .match_header("authorization", "Bearer jz_candidate_value")
            .with_status(200)
            .with_body(exchange_body(&token, "unbound"))
            .create();
        let out = exchange_candidate(&ANYWRITE, &base, &key, " jz_candidate_value\n").unwrap();
        mock.assert();
        assert_eq!(out.state, DeviceState::Unbound);
        let err = exchange_candidate(&ANYWRITE, &base, &key, "  ").unwrap_err();
        assert!(matches!(err, DeviceProofError::NotConnected));
    });
}

#[test]
fn proof_errors_keep_their_codes_when_mapped_to_auth_errors() {
    let refused = |status, code: &str| DeviceProofError::Refused {
        status,
        code: code.to_owned(),
    };
    assert!(matches!(
        into_auth_error(refused(401, "invalid_token")),
        AuthError::Unauthorized
    ));
    for (error, status, code) in [
        (
            refused(403, "device_limit_reached"),
            403,
            "device_limit_reached",
        ),
        (DeviceProofError::Unapproved, 403, "device_unapproved"),
        (
            DeviceProofError::KeyUnavailable("x".into()),
            503,
            "device_key_unavailable",
        ),
    ] {
        match into_auth_error(error) {
            AuthError::Http(HttpError::Status {
                code: got,
                body_excerpt,
            }) => {
                assert_eq!(got, status);
                assert_eq!(error_code(&body_excerpt).as_deref(), Some(code));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[cfg(feature = "device-proof-test-key")]
#[test]
fn test_support_keys_are_deterministic_and_never_a_store() {
    use super::test_support::*;
    assert_eq!(jkt_for_seed("a"), jkt_for_seed("a"));
    assert_ne!(jkt_for_seed("a"), jkt_for_seed("b"));
    let _guard = test_env::lock();
    std::env::remove_var(SEED_ENV);
    assert_eq!(
        DeviceKey::load_or_create().unwrap_err().code(),
        "device_key_unavailable"
    );
    std::env::set_var(SEED_ENV, "a");
    assert_eq!(
        DeviceKey::load_or_create().unwrap().jkt(),
        jkt_for_seed("a")
    );
    std::env::set_var(SEED_ENV, "unavailable");
    assert_eq!(
        DeviceKey::load_or_create().unwrap_err().code(),
        "device_key_unavailable"
    );
    std::env::remove_var(SEED_ENV);
}
