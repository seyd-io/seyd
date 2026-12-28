// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Robot-side verification of pilot session tokens (ADR 0012).
//!
//! A session token is an ES256 JWT minted by the cloud with Seyd's own key. The
//! cloud checks it when a pilot signs in to signaling; the robot checks it
//! again in the pilot's `hello`, because the robot is what moves. Here "this
//! token is for *this* robot" and "this token may drive" are decided by the
//! machine they protect, not taken on trust from the signal server's session.

use crate::engine::Role;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long past its `exp` a token is still accepted.
///
/// A token lives five minutes, but a pilot presents the same one again each
/// time it re-races after a dropped link, on a signaling connection the cloud
/// authenticated while the token was fresh. Enforcing `exp` to the second would
/// lock a driver out of their own robot at the first network blip after five
/// minutes. One hour matches the longest a hosted signaling connection lives,
/// after which the cloud demands a fresh token itself; it also absorbs a robot
/// clock that is off by minutes.
pub const EXPIRY_GRACE: Duration = Duration::from_secs(3600);

/// At most one key fetch per this interval, so tokens naming unknown keys
/// cannot make the robot hammer the cloud.
const REFETCH_MIN_INTERVAL: Duration = Duration::from_secs(5);
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a token was refused. `as_str` is the `denied` reason on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// The pilot presented no token.
    Missing,
    /// Malformed, wrongly signed, or for another robot.
    Rejected,
    /// Older than its expiry plus [`EXPIRY_GRACE`].
    Expired,
    /// The cloud's key could not be fetched, so nothing can be verified.
    KeysUnavailable,
}

impl AuthError {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthError::Missing => "token-required",
            AuthError::Rejected => "token-rejected",
            AuthError::Expired => "token-expired",
            AuthError::KeysUnavailable => "token-unverifiable",
        }
    }
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    aud: Audience,
    exp: u64,
    #[serde(default)]
    scope: String,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    #[serde(default)]
    crv: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    x: String,
    #[serde(default)]
    y: String,
}

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

/// Uncompressed P-256 points by key id.
type Keys = HashMap<String, Vec<u8>>;

#[derive(Default)]
struct KeyCache {
    keys: Keys,
    last_fetch: Option<Instant>,
}

/// Verifies session tokens for one robot against its cloud's published keys.
pub struct TokenVerifier {
    robot_id: String,
    jwks_url: String,
    cache: tokio::sync::Mutex<KeyCache>,
}

impl TokenVerifier {
    /// `signal_url` is the robot's own signal server; its keys are published
    /// on the same origin, at `/.well-known/seyd-session-jwks.json`.
    pub fn new(robot_id: &str, signal_url: &str) -> anyhow::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            robot_id: robot_id.to_string(),
            jwks_url: jwks_url(signal_url)?,
            cache: Default::default(),
        }))
    }

    /// Fetch the keys ahead of the first pilot. Failure is only logged: the
    /// first token to verify tries again.
    pub async fn prefetch(&self) {
        let mut cache = self.cache.lock().await;
        self.refresh(&mut cache).await;
    }

    async fn refresh(&self, cache: &mut KeyCache) {
        if cache
            .last_fetch
            .is_some_and(|t| t.elapsed() < REFETCH_MIN_INTERVAL)
        {
            return;
        }
        cache.last_fetch = Some(Instant::now());
        match fetch_keys(&self.jwks_url).await {
            Ok(keys) => cache.keys = keys,
            Err(e) => {
                tracing::warn!(url = %self.jwks_url, error = %e, "could not fetch the session token keys")
            }
        }
    }

    /// Check `token` and return the most it entitles the pilot to:
    /// [`Role::Driver`] for scope `drive`, [`Role::Observer`] for `observe`.
    pub async fn verify(&self, token: Option<&str>) -> Result<Role, AuthError> {
        let token = token.filter(|t| !t.is_empty()).ok_or(AuthError::Missing)?;
        let (signed, sig) = token.rsplit_once('.').ok_or(AuthError::Rejected)?;
        let (header, payload) = signed.split_once('.').ok_or(AuthError::Rejected)?;
        let header: Header = decode_json(header)?;
        // Pinned: the algorithm is never the token's choice.
        if header.alg != "ES256" {
            return Err(AuthError::Rejected);
        }
        let kid = header.kid.ok_or(AuthError::Rejected)?;
        let sig = URL_SAFE_NO_PAD
            .decode(sig)
            .map_err(|_| AuthError::Rejected)?;

        let key = {
            let mut cache = self.cache.lock().await;
            if !cache.keys.contains_key(&kid) {
                // First use, or the cloud changed its key.
                self.refresh(&mut cache).await;
            }
            match cache.keys.get(&kid) {
                Some(k) => k.clone(),
                None if cache.keys.is_empty() => return Err(AuthError::KeysUnavailable),
                None => return Err(AuthError::Rejected),
            }
        };
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, key)
            .verify(signed.as_bytes(), &sig)
            .map_err(|_| AuthError::Rejected)?;

        // Only signed claims are looked at from here on.
        let claims: Claims = decode_json(payload)?;
        let for_us = match &claims.aud {
            Audience::One(a) => *a == self.robot_id,
            Audience::Many(v) => v.contains(&self.robot_id),
        };
        if !for_us {
            return Err(AuthError::Rejected);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if now > claims.exp.saturating_add(EXPIRY_GRACE.as_secs()) {
            return Err(AuthError::Expired);
        }
        match claims.scope.as_str() {
            "drive" => Ok(Role::Driver),
            "observe" => Ok(Role::Observer),
            _ => Err(AuthError::Rejected),
        }
    }
}

fn decode_json<T: serde::de::DeserializeOwned>(part: &str) -> Result<T, AuthError> {
    let raw = URL_SAFE_NO_PAD
        .decode(part)
        .map_err(|_| AuthError::Rejected)?;
    serde_json::from_slice(&raw).map_err(|_| AuthError::Rejected)
}

fn jwks_url(signal_url: &str) -> anyhow::Result<String> {
    let mut url = reqwest::Url::parse(signal_url)
        .map_err(|e| anyhow::anyhow!("bad signal_url {signal_url:?}: {e}"))?;
    let scheme = match url.scheme() {
        "wss" | "https" => "https",
        "ws" | "http" => "http",
        other => anyhow::bail!("signal_url has scheme {other:?}; expected ws or wss"),
    };
    url.set_scheme(scheme)
        .map_err(|_| anyhow::anyhow!("could not rewrite the scheme of {signal_url:?}"))?;
    url.set_path("/.well-known/seyd-session-jwks.json");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.into())
}

async fn fetch_keys(url: &str) -> anyhow::Result<Keys> {
    let body = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()?
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let keys = parse_keys(&body)?;
    anyhow::ensure!(!keys.is_empty(), "no usable P-256 key in the JWKS");
    Ok(keys)
}

fn parse_keys(body: &[u8]) -> anyhow::Result<Keys> {
    let set: Jwks = serde_json::from_slice(body)?;
    let mut keys = Keys::new();
    for k in set.keys {
        let (Some(kid), "EC", "P-256") = (k.kid, k.kty.as_str(), k.crv.as_str()) else {
            continue;
        };
        let (Ok(x), Ok(y)) = (URL_SAFE_NO_PAD.decode(k.x), URL_SAFE_NO_PAD.decode(k.y)) else {
            continue;
        };
        if x.len() == 32 && y.len() == 32 {
            keys.insert(kid, [&[4u8][..], &x, &y].concat());
        }
    }
    Ok(keys)
}

/// A stand-in cloud: a signing key, its JWKS, and tokens minted the way
/// `cloud/api` mints them.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    pub struct Mint {
        key: EcdsaKeyPair,
        pub kid: &'static str,
    }

    pub fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    impl Mint {
        pub fn new(kid: &'static str) -> Self {
            let rng = SystemRandom::new();
            let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            let key =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, doc.as_ref(), &rng)
                    .unwrap();
            Self { key, kid }
        }

        pub fn jwks(&self) -> String {
            let p = self.key.public_key().as_ref();
            serde_json::json!({"keys": [{
                "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig", "kid": self.kid,
                "x": URL_SAFE_NO_PAD.encode(&p[1..33]), "y": URL_SAFE_NO_PAD.encode(&p[33..65]),
            }]})
            .to_string()
        }

        pub fn sign(&self, header: serde_json::Value, claims: serde_json::Value) -> String {
            let signed = format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(header.to_string()),
                URL_SAFE_NO_PAD.encode(claims.to_string())
            );
            let sig = self
                .key
                .sign(&SystemRandom::new(), signed.as_bytes())
                .unwrap();
            format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
        }

        pub fn token(&self, robot: &str, scope: &str, exp: u64) -> String {
            self.sign(
                serde_json::json!({"alg": "ES256", "kid": self.kid}),
                serde_json::json!({"iss": "https://seyd.io", "sub": "user:1", "aud": robot, "scope": scope, "exp": exp}),
            )
        }

        /// A verifier that already holds this mint's key and cannot fetch.
        pub fn verifier(&self, robot: &str) -> Arc<TokenVerifier> {
            let v = TokenVerifier::new(robot, "ws://127.0.0.1:1/ws").unwrap();
            *v.cache.try_lock().unwrap() = KeyCache {
                keys: parse_keys(self.jwks().as_bytes()).unwrap(),
                last_fetch: Some(Instant::now()),
            };
            v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{now, Mint};
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn scope_decides_the_most_a_pilot_may_be() {
        let m = Mint::new("k");
        let v = m.verifier("r1");
        let exp = now() + 300;
        let check = |scope: &'static str| {
            let (t, v) = (m.token("r1", scope, exp), v.clone());
            async move { v.verify(Some(&t)).await }
        };
        assert_eq!(check("drive").await, Ok(Role::Driver));
        assert_eq!(check("observe").await, Ok(Role::Observer));
        assert_eq!(check("").await, Err(AuthError::Rejected));
    }

    #[tokio::test]
    async fn a_token_for_another_robot_is_refused() {
        let m = Mint::new("k");
        let t = m.token("r2", "drive", now() + 300);
        assert_eq!(
            m.verifier("r1").verify(Some(&t)).await,
            Err(AuthError::Rejected)
        );
    }

    #[tokio::test]
    async fn forged_and_malformed_tokens_are_refused() {
        let (m, other) = (Mint::new("k"), Mint::new("k"));
        let v = m.verifier("r1");
        // Right key id, wrong key.
        let forged = other.token("r1", "drive", now() + 300);
        assert_eq!(v.verify(Some(&forged)).await, Err(AuthError::Rejected));
        // Claims swapped under a valid signature.
        let good = m.token("r1", "observe", now() + 300);
        let p: Vec<&str> = good.split('.').collect();
        let claims = URL_SAFE_NO_PAD
            .encode(serde_json::json!({"aud":"r1","scope":"drive","exp":now()+300}).to_string());
        let swapped = format!("{}.{claims}.{}", p[0], p[2]);
        assert_eq!(v.verify(Some(&swapped)).await, Err(AuthError::Rejected));
        // The token does not get to choose its algorithm.
        let none = m.sign(
            serde_json::json!({"alg": "none", "kid": "k"}),
            serde_json::json!({"aud": "r1", "scope": "drive", "exp": now() + 300}),
        );
        assert_eq!(v.verify(Some(&none)).await, Err(AuthError::Rejected));
        for junk in ["garbage", "a.b.c", "..", "."] {
            assert_eq!(v.verify(Some(junk)).await, Err(AuthError::Rejected));
        }
        assert_eq!(v.verify(None).await, Err(AuthError::Missing));
        assert_eq!(v.verify(Some("")).await, Err(AuthError::Missing));
    }

    #[tokio::test]
    async fn a_reconnecting_pilot_outlives_its_token_but_not_forever() {
        let m = Mint::new("k");
        let v = m.verifier("r1");
        let grace = EXPIRY_GRACE.as_secs();
        let recent = m.token("r1", "drive", now() - grace / 2);
        assert_eq!(v.verify(Some(&recent)).await, Ok(Role::Driver));
        let old = m.token("r1", "drive", now() - grace - 60);
        assert_eq!(v.verify(Some(&old)).await, Err(AuthError::Expired));
    }

    #[tokio::test]
    async fn no_keys_means_nobody_gets_in() {
        let m = Mint::new("k");
        // Port 1 refuses: the cloud's key cannot be had.
        let v = TokenVerifier::new("r1", "ws://127.0.0.1:1/ws").unwrap();
        let t = m.token("r1", "drive", now() + 300);
        assert_eq!(v.verify(Some(&t)).await, Err(AuthError::KeysUnavailable));
    }

    #[tokio::test]
    async fn keys_come_from_the_signal_servers_origin() {
        let m = Mint::new("k");
        let body = m.jwks();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws?x=1", l.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"GET /.well-known/seyd-session-jwks.json "));
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            s.write_all((head + &body).as_bytes()).await.unwrap();
        });
        let v = TokenVerifier::new("r1", &url).unwrap();
        let t = m.token("r1", "drive", now() + 300);
        assert_eq!(v.verify(Some(&t)).await, Ok(Role::Driver));
    }

    #[test]
    fn jwks_url_follows_the_signal_url() {
        assert_eq!(
            jwks_url("wss://signal.example/ws").unwrap(),
            "https://signal.example/.well-known/seyd-session-jwks.json"
        );
        assert!(jwks_url("ftp://x/ws").is_err());
    }
}
