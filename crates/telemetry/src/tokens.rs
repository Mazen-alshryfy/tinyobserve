use std::fmt;

use sha2::{Digest, Sha256};
use subtle::{Choice, ConstantTimeEq};

/// Debug view of a token list that prints only how many tokens it holds.
pub struct Redacted<'a>(
    /// The tokens to hide.
    pub &'a [String],
);

impl fmt::Debug for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{} redacted]", self.0.len())
    }
}

/// Why a list of API tokens is unusable.
#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    /// The list is empty.
    NoTokens,
    /// A token is the empty string.
    EmptyToken,
}

/// Accepts a token list only when it is non-empty and holds no empty token.
pub fn validate_tokens(tokens: &[String]) -> Result<(), TokenError> {
    if tokens.is_empty() {
        return Err(TokenError::NoTokens);
    }
    if tokens.iter().any(String::is_empty) {
        return Err(TokenError::EmptyToken);
    }
    Ok(())
}

/// Checks an `Authorization` header value against every token without an early exit.
#[must_use]
pub fn accepts_bearer(tokens: &[String], authorization: Option<&[u8]>) -> bool {
    const PREFIX: &[u8] = b"bearer ";
    let Some(header) = authorization else {
        return false;
    };
    if header.len() < PREFIX.len() || !header[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return false;
    }
    accepts_token(tokens, &header[PREFIX.len()..])
}

/// Checks a presented token against every configured token without an early exit.
/// Both sides are hashed first so the comparison time does not depend on token length.
#[must_use]
pub fn accepts_token(tokens: &[String], presented: &[u8]) -> bool {
    let presented = digest(presented);
    tokens
        .iter()
        .fold(Choice::from(0), |found, token| {
            found | digest(token.as_bytes()).ct_eq(&presented)
        })
        .into()
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_debug_hides_tokens() {
        let tokens = vec!["secret-one".to_owned(), "secret-two".to_owned()];
        let shown = format!("{:?}", Redacted(&tokens));
        assert_eq!(shown, "[2 redacted]");
        assert!(!shown.contains("secret"));
    }

    #[test]
    fn validates_and_accepts() {
        let a = vec!["a".to_owned()];
        assert_eq!(validate_tokens(&[]), Err(TokenError::NoTokens));
        assert_eq!(
            validate_tokens(&[String::new()]),
            Err(TokenError::EmptyToken)
        );
        assert_eq!(validate_tokens(&a), Ok(()));
        assert!(accepts_bearer(&a, Some(b"Bearer a")));
        assert!(!accepts_bearer(&a, Some(b"Bearer b")));
    }

    #[test]
    fn accepts_token_by_exact_match_only() {
        let tokens = vec!["secret".to_owned(), "other-token".to_owned()];
        assert!(accepts_token(&tokens, b"secret"));
        assert!(accepts_token(&tokens, b"other-token"));
        assert!(!accepts_token(&tokens, b"secre"));
        assert!(!accepts_token(&tokens, b"secrex"));
        assert!(!accepts_token(&tokens, b"secret-and-more"));
        assert!(!accepts_token(&tokens, b""));
    }

    #[test]
    fn digest_is_fixed_size() {
        let long = [7u8; 1000];
        for input in [&b""[..], b"a", &long] {
            assert_eq!(digest(input).len(), 32);
        }
        assert_ne!(digest(b"a"), digest(b"b"));
        assert_ne!(digest(b""), digest(&long));
    }
}
