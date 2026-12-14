//! The DER bytes of the PEM text of a PKCS #8 key, for the keys of APNs and FCM.
use data_encoding::BASE64;
use zeroize::Zeroizing;

/// The lines around the base64 text of a PKCS #8 key.
const BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const END: &str = "-----END PRIVATE KEY-----";

/// The DER bytes of the PEM text `pem`, or `None` when it is not one. The text can be on one line with `\n` escapes,
/// as a `.env` file holds it.
pub(crate) fn pkcs8_der_of(pem: &str) -> Option<Zeroizing<Vec<u8>>> {
    let text = Zeroizing::new(pem.replace("\\n", "\n"));
    let body = text.trim().strip_prefix(BEGIN).and_then(|rest| rest.strip_suffix(END))?;
    let compact: Zeroizing<String> = Zeroizing::new(body.chars().filter(|c| !c.is_whitespace()).collect());
    BASE64.decode(compact.as_bytes()).map(Zeroizing::new).ok()
}
