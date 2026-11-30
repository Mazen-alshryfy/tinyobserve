use hyper::header::HeaderValue;

use crate::hex;

pub(crate) const COOKIE: &str = "tinyobserve_session";

const MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

/// The hex-decoded token of the one session cookie, or `None` if it is absent or malformed.
pub(crate) fn presented<'a>(
    cookie_headers: impl IntoIterator<Item = &'a HeaderValue>,
) -> Option<Vec<u8>> {
    let mut found = None;
    for header in cookie_headers {
        for pair in header.to_str().ok()?.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if name == COOKIE && found.replace(value).is_some() {
                return None;
            }
        }
    }
    unhex(found?)
}

pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

pub(crate) fn set_cookie(token: &str, secure: bool) -> String {
    cookie(&hex(token.as_bytes()), MAX_AGE_SECS, secure)
}

pub(crate) fn clear_cookie(secure: bool) -> String {
    cookie("", 0, secure)
}

fn cookie(value: &str, max_age: u64, secure: bool) -> String {
    let secure = if secure { "; Secure" } else { "" };
    format!("{COOKIE}={value}; Path=/api; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presented_from(headers: &[&'static str]) -> Option<Vec<u8>> {
        let values: Vec<_> = headers
            .iter()
            .map(|h| HeaderValue::from_static(h))
            .collect();
        presented(&values)
    }

    #[test]
    fn reads_the_hex_encoded_token() {
        assert_eq!(
            presented_from(&["tinyobserve_session=736563726574"]),
            Some(b"secret".to_vec())
        );
        assert_eq!(
            presented_from(&["a=1; tinyobserve_session=ABcd ;b=2"]),
            Some(vec![0xab, 0xcd])
        );
        assert_eq!(
            presented_from(&["a=1", "tinyobserve_session=00"]),
            Some(vec![0])
        );
    }

    #[test]
    fn refuses_malformed_or_ambiguous_cookies() {
        for headers in [
            &[][..],
            &["a=1"],
            &["tinyobserve_session=abc"],
            &["tinyobserve_session=zz"],
            &["tinyobserve_session=+1"],
            &["tinyobserve_session=00; tinyobserve_session=00"],
            &["tinyobserve_session=00", "tinyobserve_session=00"],
            &["xtinyobserve_session=00"],
        ] {
            assert_eq!(presented_from(headers), None, "{headers:?}");
        }
    }

    #[test]
    fn set_cookie_carries_every_attribute() {
        assert_eq!(
            set_cookie("secret", false),
            "tinyobserve_session=736563726574; Path=/api; Max-Age=2592000; HttpOnly; SameSite=Strict"
        );
        assert!(set_cookie("secret", true).ends_with("; Secure"));
    }

    #[test]
    fn clear_cookie_expires_with_the_same_attributes() {
        assert_eq!(
            clear_cookie(true),
            "tinyobserve_session=; Path=/api; Max-Age=0; HttpOnly; SameSite=Strict; Secure"
        );
    }
}
