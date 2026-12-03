//! The FCM client against a local stand-in for Google's token endpoint
//! and FCM HTTP v1: a signed assertion buys an access token, which is
//! reused; a message carries only `{kid, ct}`; `UNREGISTERED` means the
//! token is dead.
//!
//! `tests/fixtures/test-service-account-key.pem` is an RSA key made for
//! these tests and nothing else.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use core_schema::push::{PushOutcome, PushPriority, SealedPush};
use push_relay::Service as _;
use push_relay::fcm::Fcm;
use ring::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey};
use serde_json::{Value, json};
use testkit::FakeFcm;

const KEY: &str = include_str!("fixtures/test-service-account-key.pem");

/// Checks an assertion as Google would: RS256 by the account's key, for
/// FCM, addressed to the token endpoint.
fn check_assertion(assertion: &str, token_uri: &str) {
    let key = RsaKeyPair::from_pkcs8(&pkcs8()).unwrap();
    let parts: Vec<&str> = assertion.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(
        header,
        json!({ "alg": "RS256", "typ": "JWT", "kid": "key-1" })
    );
    assert_eq!(claims["iss"], "relay@test.iam.gserviceaccount.com");
    assert_eq!(
        claims["scope"],
        "https://www.googleapis.com/auth/firebase.messaging"
    );
    assert_eq!(claims["aud"], token_uri);
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        3600
    );
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_key().as_ref())
        .verify(
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
            &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
        )
        .expect("the assertion is signed by the account's key");
}

fn pkcs8() -> Vec<u8> {
    use base64::engine::general_purpose::STANDARD;
    let body: String = KEY.lines().filter(|l| !l.starts_with("-----")).collect();
    STANDARD.decode(body).unwrap()
}

fn push(token: &str, priority: PushPriority) -> SealedPush {
    SealedPush {
        token: token.to_owned(),
        priority,
        ttl_secs: 537,
        kid: [0xfb; 8],
        ct: vec![0xff, 0x00, 0xfe],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pushes_reach_fcm_as_data_only_messages() {
    let google = FakeFcm::start("test-project", check_assertion).await;
    google.state().dead_tokens.push("dead".to_owned());
    let fcm = Fcm::new(&google.account(KEY), &google.base).unwrap();

    assert_eq!(
        fcm.send(&push("phone", PushPriority::High)).await.unwrap(),
        PushOutcome::Delivered
    );
    assert_eq!(
        fcm.send(&push("phone", PushPriority::Normal))
            .await
            .unwrap(),
        PushOutcome::Delivered
    );
    assert_eq!(
        fcm.send(&push("dead", PushPriority::High)).await.unwrap(),
        PushOutcome::TokenInvalidated
    );
    let failed = fcm
        .send(&push("boom", PushPriority::High))
        .await
        .unwrap_err();
    assert!(
        failed.contains("500") && failed.contains("INTERNAL"),
        "{failed}"
    );
    assert!(!failed.contains("boom"), "the token stays out of errors");

    {
        let google = google.state();
        assert_eq!(google.tokens_issued, 1, "the access token is reused");
        assert_eq!(
            google.messages[0],
            json!({ "message": {
                "token": "phone",
                "data": { "kid": "-_v7-_v7-_s", "ct": "_wD-" },
                "android": { "priority": "HIGH", "ttl": "537s" },
            } })
        );
        assert_eq!(
            google.messages[1]["message"]["android"]["priority"],
            "NORMAL"
        );
    }

    // A rejected access token is dropped: the next push gets a new one.
    google.state().expire_next = true;
    assert!(fcm.send(&push("phone", PushPriority::High)).await.is_err());
    fcm.send(&push("phone", PushPriority::High)).await.unwrap();
    assert_eq!(google.state().tokens_issued, 2);
}

#[test]
fn a_broken_service_account_is_refused() {
    assert!(Fcm::new("{}", "https://fcm.googleapis.com").is_err());
    let not_rsa = json!({
        "project_id": "p", "private_key_id": "k", "client_email": "e", "token_uri": "t",
        "private_key": "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
    });
    assert!(Fcm::new(&not_rsa.to_string(), "https://fcm.googleapis.com").is_err());
}
