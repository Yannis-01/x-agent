//! Tencent Cloud API 3.0 request signing (TC3-HMAC-SHA256). Pure functions:
//! no clock, network or secret storage is read here.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// The service, host and version of Yuanbao search.
pub const SERVICE: &str = "wsa";
pub const HOST: &str = "wsa.tencentcloudapi.com";
/// The API version of the `SearchPro` action.
pub const API_VERSION: &str = "2025-05-08";
/// The Yuanbao search action.
pub const ACTION: &str = "SearchPro";
/// The content type every signed request uses.
pub const CONTENT_TYPE: &str = "application/json; charset=utf-8";

/// Everything a signature depends on except the secret, the body and the clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SigningTarget<'a> {
    pub host: &'a str,
    pub service: &'a str,
    pub action: &'a str,
    pub version: &'a str,
}

/// The one signing target this plugin signs: Yuanbao `SearchPro`.
pub const YUANBAO_SEARCH: SigningTarget<'static> = SigningTarget {
    host: HOST,
    service: SERVICE,
    action: ACTION,
    version: API_VERSION,
};

/// One signed request, ready to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The UTC calendar date of a Unix timestamp, as `YYYY-MM-DD`.
///
/// The signing scope uses the UTC date, not the local date: a request signed
/// just after midnight in UTC+8 belongs to the previous UTC day.
pub fn utc_date(unix_seconds: u64) -> String {
    const SECONDS_PER_DAY: u64 = 86_400;
    let days = unix_seconds / SECONDS_PER_DAY;
    // Howard Hinnant's civil-from-days algorithm.
    let z = i64::try_from(days).unwrap_or(i64::MAX) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

/// Lower-case hexadecimal SHA-256 of `data`.
fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// HMAC-SHA256 under `key`, as raw bytes.
fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// The names of the headers that take part in the signature.
const SIGNED_HEADERS: &str = "content-type;host;x-tc-action";

/// The signed headers in canonical form: lower-case names, trimmed values,
/// sorted by name.
fn canonical_headers(target: SigningTarget<'_>) -> String {
    format!(
        "content-type:{CONTENT_TYPE}\nhost:{}\nx-tc-action:{}\n",
        target.host,
        target.action.to_lowercase()
    )
}

/// The canonical request of the signed POST. The action header is folded to
/// lower case here and only here; the sent header keeps the action's spelling.
pub fn canonical_request(target: SigningTarget<'_>, body: &[u8]) -> String {
    format!(
        "POST\n/\n\n{}\n{SIGNED_HEADERS}\n{}",
        canonical_headers(target),
        sha256_hex(body)
    )
}

/// The string Tencent Cloud signs for one request.
pub fn string_to_sign(target: SigningTarget<'_>, body: &[u8], unix_seconds: u64) -> String {
    format!(
        "TC3-HMAC-SHA256\n{unix_seconds}\n{}\n{}",
        credential_scope(target, unix_seconds),
        sha256_hex(canonical_request(target, body).as_bytes())
    )
}

/// The credential scope of one signed request.
pub fn credential_scope(target: SigningTarget<'_>, unix_seconds: u64) -> String {
    format!("{}/{}/tc3_request", utc_date(unix_seconds), target.service)
}

/// Sign one JSON request to Yuanbao `SearchPro`.
pub fn sign_request(
    secret_id: &str,
    secret_key: &str,
    body: &[u8],
    unix_seconds: u64,
) -> SignedRequest {
    sign_for_target(secret_id, secret_key, YUANBAO_SEARCH, body, unix_seconds)
}

/// Sign a request for any Tencent Cloud API 3.0 endpoint. Only the secret and
/// the clock stay outside this function, so other Tencent Cloud integrations
/// can reuse the signer without knowing the search service.
pub fn sign_for_target(
    secret_id: &str,
    secret_key: &str,
    target: SigningTarget<'_>,
    body: &[u8],
    unix_seconds: u64,
) -> SignedRequest {
    let scope = credential_scope(target, unix_seconds);
    let timestamp = unix_seconds.to_string();
    let string_to_sign = string_to_sign(target, body, unix_seconds);
    let secret_date = hmac(
        format!("TC3{secret_key}").as_bytes(),
        utc_date(unix_seconds).as_bytes(),
    );
    let secret_service = hmac(&secret_date, target.service.as_bytes());
    let secret_signing = hmac(&secret_service, b"tc3_request");
    let signature = hex::encode(hmac(&secret_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "TC3-HMAC-SHA256 Credential={secret_id}/{scope}, SignedHeaders={SIGNED_HEADERS}, Signature={signature}"
    );
    SignedRequest {
        url: format!("https://{}/", target.host),
        headers: vec![
            ("Authorization".into(), authorization),
            ("Content-Type".into(), CONTENT_TYPE.to_owned()),
            ("Host".into(), target.host.to_owned()),
            ("X-TC-Action".into(), target.action.to_owned()),
            ("X-TC-Version".into(), target.version.to_owned()),
            ("X-TC-Timestamp".into(), timestamp),
        ],
        body: body.to_vec(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/signing.rs"]
mod tests;
