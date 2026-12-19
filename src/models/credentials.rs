//! Fleet keys and server tokens: `{id}|{secret}`, as Sanctum's tokens are. The id finds the row,
//! and the secret's SHA-256 is compared with the stored one in constant time.

use laravel::str::Ulid;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// A new secret: 48 random letters and digits, from the operating system.
pub(crate) fn secret() -> String {
    laravel::str::random(48)
}

/// The SHA-256 of `secret`, in hex, as the row keeps it.
pub(crate) fn hash(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The plain text of a key or token: its row's id and its secret.
pub(crate) fn plain_text(id: Ulid, secret: &str) -> String {
    format!("{id}|{secret}")
}

/// The id and the secret of a key or token, or `None` for text that isn't one.
pub(crate) fn split(token: &str) -> Option<(Ulid, &str)> {
    let (id, secret) = token.split_once('|')?;
    Some((id.parse().ok()?, secret))
}

/// Whether `secret`'s SHA-256 is `stored`, compared in constant time: digests of one length, so
/// not even the length shows.
pub(crate) fn matches(secret: &str, stored: &str) -> bool {
    hash(secret).as_bytes().ct_eq(stored.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_its_rows_id_and_a_secret_kept_as_its_hash() {
        let id: Ulid = "01K7XRWX0E4CMFRGZ8F5T0XFJN".parse().unwrap();
        let secret = secret();
        assert_eq!(secret.len(), 48);
        assert!(secret.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        assert_ne!(secret, super::secret(), "random each time");

        let token = plain_text(id, &secret);
        assert_eq!(split(&token), Some((id, secret.as_str())));
        let stored = hash(&secret);
        assert_eq!(stored.len(), 64);
        assert!(matches(&secret, &stored));
        assert!(!matches(&secret[1..], &stored), "a part of it");
        assert!(!matches(&format!("{secret}x"), &stored), "longer");
        assert!(!matches("", &stored));

        for junk in [
            "",
            "|",
            "secret",
            "not-an-id|secret",
            "01K7XRWX0E4CMFRGZ8F5T0XFJN",
        ] {
            assert_eq!(split(junk), None, "{junk:?}");
        }
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
