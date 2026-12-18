//! Proving a download came from the release workflow.
//!
//! The release workflow signs `SHA256SUMS.txt` with an Ed25519 key and publishes the base64 of
//! the raw 64-byte signature as `SHA256SUMS.txt.sig`. The public half is compiled in from
//! `crates/skie-release/update-key.pub`, the desktop app's key. An archive is trusted only if that signature verifies and the archive's
//! SHA-256 is the one the signed file lists.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

use super::UpdateError;

/// The release signing public key file: base64 of the 32 raw Ed25519 key bytes; lines starting
/// with `#` are comments. It is the desktop app's: one release signs one `SHA256SUMS.txt` for
/// both (see `packaging/README.md`, "Automatic updates").
const PUBLIC_KEY_FILE: &str = include_str!("../../../skie-release/update-key.pub");

/// The compiled-in release public key, if one has been set. Without one nothing is installed.
#[must_use]
pub fn public_key() -> Option<VerifyingKey> {
    parse_public_key(PUBLIC_KEY_FILE)
}

/// The key in a public key file: its first line that is neither blank nor a comment.
pub fn parse_public_key(file: &str) -> Option<VerifyingKey> {
    let line = file
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))?;
    let bytes: [u8; 32] = BASE64.decode(line).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// Checks `signature` (base64 text, as the release workflow writes it) over `checksums`.
///
/// # Errors
///
/// When the signature isn't valid base64 of 64 bytes, or doesn't match `checksums`.
pub fn verify_checksums(
    key: &VerifyingKey,
    checksums: &[u8],
    signature: &[u8],
) -> Result<(), UpdateError> {
    let text = std::str::from_utf8(signature)
        .map_err(|error| UpdateError::Verify(format!("the signature is not text: {error}")))?;
    let raw: [u8; 64] = BASE64
        .decode(text.trim())
        .map_err(|error| UpdateError::Verify(format!("the signature is not base64: {error}")))?
        .try_into()
        .map_err(|bytes: Vec<u8>| {
            UpdateError::Verify(format!("the signature is {} bytes, not 64", bytes.len()))
        })?;
    key.verify_strict(checksums, &Signature::from_bytes(&raw))
        .map_err(|error| {
            UpdateError::Verify(format!(
                "the checksums are not signed by the release key ({error})"
            ))
        })
}

/// The SHA-256 (lower-case hex) that `sha256sum` output lists for `file`.
#[must_use]
pub fn listed_hash(checksums: &str, file: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        (name == file && hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// SHA-256 of a file, as lower-case hex.
///
/// # Errors
///
/// When the file can't be opened or read.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(path)?;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            break;
        };
        hasher.update(chunk);
    }
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            // Writing to a String cannot fail.
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer as _, SigningKey};

    use super::*;

    /// A throwaway key made with `openssl genpkey -algorithm ed25519`, and the signature
    /// `openssl pkeyutl -sign -rawin` made over [`OPENSSL_SUMS`] with it, exactly as the release
    /// workflow does (`base64 -w0` of the raw signature). Proves the two tools agree.
    const OPENSSL_PUBLIC_KEY: &str = "F4rcx4y5pFO50kr6G7rNod7GBFe0+ikqrC4WIT7R9n0=";
    const OPENSSL_SIGNATURE: &str =
        "YgfUOdytarXBtiPNDr2HwasA+B3NHTR7I9MAmeeV4h38o2WmHHtqkoVMGGk2lrMp7PLyHsThNVfBBJgY42E2CQ==";
    const OPENSSL_SUMS: &str = "\
ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb  skie-tui-0.2.0-x86_64-unknown-linux-gnu.tar.gz
3e23e8160039594a33894f6564e1b1348bbd7a0088d42c4acb73eeaed59c009d  skie-tui-0.2.0-x86_64-pc-windows-msvc.zip
";

    #[test]
    fn a_signature_made_by_openssl_verifies() {
        let file = format!("# test key\n{OPENSSL_PUBLIC_KEY}\n");
        let key = parse_public_key(&file).unwrap();
        assert_eq!(
            verify_checksums(&key, OPENSSL_SUMS.as_bytes(), OPENSSL_SIGNATURE.as_bytes()),
            Ok(())
        );
        let tampered = OPENSSL_SUMS.replace("ca97", "ca98");
        assert!(
            verify_checksums(&key, tampered.as_bytes(), OPENSSL_SIGNATURE.as_bytes()).is_err(),
            "a changed checksum file must not verify"
        );
        assert_eq!(
            listed_hash(OPENSSL_SUMS, "skie-tui-0.2.0-x86_64-pc-windows-msvc.zip").as_deref(),
            Some("3e23e8160039594a33894f6564e1b1348bbd7a0088d42c4acb73eeaed59c009d")
        );
    }

    #[test]
    fn signatures_are_checked_against_the_key_and_the_content() {
        let signing = SigningKey::from_bytes(&[7; 32]);
        let key = signing.verifying_key();
        let sums = b"abc  skie-tui-0.2.0-aarch64-apple-darwin.tar.gz\n";
        let signature = BASE64.encode(signing.sign(sums).to_bytes());
        assert_eq!(verify_checksums(&key, sums, signature.as_bytes()), Ok(()));
        assert_eq!(
            verify_checksums(&key, sums, format!("{signature}\n").as_bytes()),
            Ok(()),
            "a trailing newline is fine"
        );
        assert!(verify_checksums(&key, b"tampered", signature.as_bytes()).is_err());
        let other = SigningKey::from_bytes(&[8; 32]).verifying_key();
        assert!(verify_checksums(&other, sums, signature.as_bytes()).is_err());
        assert!(verify_checksums(&key, sums, b"not base64!").is_err());
        assert!(verify_checksums(&key, sums, BASE64.encode([0; 10]).as_bytes()).is_err());
        assert!(verify_checksums(&key, sums, &[0xff, 0xfe]).is_err());
    }

    #[test]
    fn the_public_key_file_may_hold_comments_or_nothing() {
        let key = SigningKey::from_bytes(&[7; 32]).verifying_key();
        let file = format!(
            "# skie-tui release key\n\n{}\n",
            BASE64.encode(key.to_bytes())
        );
        assert_eq!(parse_public_key(&file), Some(key));
        assert_eq!(parse_public_key("# no key yet\n"), None);
        assert_eq!(parse_public_key("not-base64"), None);
        assert_eq!(parse_public_key(&BASE64.encode([1; 31])), None);
    }

    #[test]
    fn the_committed_key_file_parses_or_is_empty() {
        let has_key = PUBLIC_KEY_FILE
            .lines()
            .any(|line| !line.trim().is_empty() && !line.trim().starts_with('#'));
        assert_eq!(
            public_key().is_some(),
            has_key,
            "update-key.pub holds a valid key or none"
        );
    }

    #[test]
    fn hashes_are_read_from_sha256sum_output() {
        let lower = "a".repeat(64);
        let sums = format!("{lower}  one.tar.gz\n{}  *two.zip\n", "B".repeat(64));
        assert_eq!(listed_hash(&sums, "one.tar.gz"), Some(lower));
        assert_eq!(
            listed_hash(&sums, "two.zip"),
            Some("b".repeat(64)),
            "binary mode marker"
        );
        assert_eq!(listed_hash(&sums, "missing"), None);
        assert_eq!(listed_hash("xyz  file\n", "file"), None, "not a SHA-256");
        assert_eq!(listed_hash(&sums, "one.tar"), None, "no prefix matches");
    }

    #[test]
    fn files_are_hashed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("abc");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let empty = dir.path().join("empty");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            sha256_file(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
