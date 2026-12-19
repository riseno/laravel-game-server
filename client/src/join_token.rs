//! Join tokens: what a player shows a match server to join a match, signed by the app with the
//! server's own secret, so the server checks it without calling the app.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::Error;

/// The token's version, and the start of every token.
const VERSION: &str = "v1";

/// The longest token `verify` reads: a match id and a player id of 64 characters each fit with
/// room to spare.
const LONGEST: usize = 1_024;

/// A join token's claims: the match, the player, and when the token expires, in Unix seconds.
///
/// ```
/// use laravel_game_server_client::Join;
///
/// let join = Join { match_id: "01K7XRWX0E4CMFRGZ8F5T0XFJN".into(), player: "7".into(), expires_at: 1_798_000_000 };
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Join {
    #[serde(rename = "m")]
    pub match_id: String,
    #[serde(rename = "p")]
    pub player: String,
    #[serde(rename = "x")]
    pub expires_at: u64,
}

/// Signs and checks join tokens: `v1.<payload>.<signature>`, where `payload` is the base64url
/// (no padding) of the JSON `{"m": match_id, "p": player, "x": expires_at}`, and `signature` the
/// base64url of HMAC-SHA256 over `v1.<payload>`, keyed with the server's signing secret as UTF-8
/// bytes. A server in another language checks it the same way.
///
/// ```
/// use std::time::{Duration, SystemTime, UNIX_EPOCH};
/// use laravel_game_server_client::{Join, JoinToken};
///
/// let now = SystemTime::now();
/// let expires_at = (now + Duration::from_secs(300)).duration_since(UNIX_EPOCH).unwrap().as_secs();
/// let join = Join { match_id: "01K7".into(), player: "7".into(), expires_at };
///
/// let token = JoinToken::sign("the server's signing secret", &join);
/// assert_eq!(JoinToken::verify("the server's signing secret", &token, now).unwrap(), join);
/// assert!(JoinToken::verify("another server's secret", &token, now).is_err());
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub struct JoinToken;

impl JoinToken {
    /// The token for `join`, signed with `secret`: the app signs each player's at allocation.
    #[must_use]
    pub fn sign(secret: &str, join: &Join) -> String {
        let payload =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(join).expect("strings and a number"));
        let signed = format!("{VERSION}.{payload}");
        let signature = URL_SAFE_NO_PAD.encode(mac(secret, &signed).finalize().into_bytes());
        format!("{signed}.{signature}")
    }

    /// The claims of `token` when `secret` signed it and it hasn't expired at `now`. The signature
    /// is checked in constant time, before anything in the token is read.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidJoinToken`] for a token that isn't one or that another secret signed, and
    /// [`Error::JoinTokenExpired`] for one whose expiry is at or before `now`.
    pub fn verify(secret: &str, token: &str, now: SystemTime) -> Result<Join, Error> {
        if token.len() > LONGEST {
            return Err(Error::InvalidJoinToken);
        }
        let (signed, signature) = token.rsplit_once('.').ok_or(Error::InvalidJoinToken)?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .map_err(|_| Error::InvalidJoinToken)?;
        mac(secret, signed)
            .verify_slice(&signature)
            .map_err(|_| Error::InvalidJoinToken)?;
        let payload = signed
            .strip_prefix(VERSION)
            .and_then(|rest| rest.strip_prefix('.'))
            .ok_or(Error::InvalidJoinToken)?;
        let join: Join = URL_SAFE_NO_PAD
            .decode(payload)
            .ok()
            .and_then(|json| serde_json::from_slice(&json).ok())
            .ok_or(Error::InvalidJoinToken)?;
        let now = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        if join.expires_at <= now {
            return Err(Error::JoinTokenExpired {
                match_id: join.match_id,
                player: join.player,
            });
        }
        Ok(join)
    }
}

/// HMAC-SHA256 keyed with `secret`, over `signed`.
fn mac(secret: &str, signed: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key");
    mac.update(signed.as_bytes());
    mac
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const SECRET: &str = "kY2vX9QeR3m7Lw0pZs8tH1uJ6cN4bA5d";

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn join() -> Join {
        Join {
            match_id: "01K7XRWX0E4CMFRGZ8F5T0XFJN".into(),
            player: "7".into(),
            expires_at: 1_000,
        }
    }

    #[test]
    fn a_token_is_the_documented_format_and_verifies_until_it_expires() {
        let token = JoinToken::sign(SECRET, &join());
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "v1");
        let payload: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(
            payload,
            serde_json::json!({"m": "01K7XRWX0E4CMFRGZ8F5T0XFJN", "p": "7", "x": 1_000})
        );
        // The signature as a server in another language would compute it.
        let expected = mac(SECRET, &format!("v1.{}", parts[1]))
            .finalize()
            .into_bytes();
        assert_eq!(URL_SAFE_NO_PAD.decode(parts[2]).unwrap(), expected.to_vec());

        assert_eq!(JoinToken::verify(SECRET, &token, at(999)).unwrap(), join());
        assert!(matches!(
            JoinToken::verify(SECRET, &token, at(1_000)),
            Err(Error::JoinTokenExpired { match_id, player }) if match_id == "01K7XRWX0E4CMFRGZ8F5T0XFJN" && player == "7"
        ));
    }

    #[test]
    fn a_token_another_secret_signed_or_anyone_changed_is_refused() {
        let token = JoinToken::sign(SECRET, &join());
        let refused = |token: &str| {
            matches!(
                JoinToken::verify(SECRET, token, at(0)),
                Err(Error::InvalidJoinToken)
            )
        };
        // `signed` with a signature of SECRET's, as only the app could make it.
        let signed_by_us = |signed: &str| {
            let signature = URL_SAFE_NO_PAD.encode(mac(SECRET, signed).finalize().into_bytes());
            format!("{signed}.{signature}")
        };
        assert!(refused(&JoinToken::sign(
            "another server's secret",
            &join()
        )));

        // Another player, with the signature of the first.
        let (_, signature) = token.rsplit_once('.').unwrap();
        let mut other = join();
        other.player = "9".into();
        let forged = JoinToken::sign(SECRET, &other);
        let (forged, _) = forged.rsplit_once('.').unwrap();
        assert!(refused(&format!("{forged}.{signature}")));

        // A later expiry, with the signature of the first.
        let mut later = join();
        later.expires_at = u64::MAX;
        let forged = JoinToken::sign("whatever", &later);
        let (forged, _) = forged.rsplit_once('.').unwrap();
        assert!(refused(&format!("{forged}.{signature}")));

        // Another version, signed properly, or no version.
        let payload = token.split('.').nth(1).unwrap();
        for signed in [format!("v2.{payload}"), payload.to_owned()] {
            assert!(refused(&signed_by_us(&signed)), "{signed}");
        }

        // A signed payload that isn't the claims.
        let claims = URL_SAFE_NO_PAD.encode(b"{\"m\": 1}");
        assert!(refused(&signed_by_us(&format!("v1.{claims}"))));

        for junk in ["", ".", "v1", "v1..", "not a token", &"a".repeat(2_000)] {
            assert!(refused(junk), "{junk:?}");
        }
        assert!(refused(&format!("{token}x")));
    }
}
