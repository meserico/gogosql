//! Trust in a download: the release's `SHA256SUMS` must carry a valid minisign signature by the
//! update key, and the package must match the digest it lists.

use crate::UpdateError;

/// The minisign public key the releases are signed with (key id 26F6B339156EB148), built in.
pub const UPDATE_PUBLIC_KEY: &str = include_str!("../../../installer/app-update.pub");

/// Checks that `signature` (the `.minisig` text) signs `data` with `public_key` (the `.pub`
/// text, comment line included).
pub fn verify_signature(public_key: &str, data: &[u8], signature: &str) -> Result<(), UpdateError> {
    let key = minisign_verify::PublicKey::decode(public_key.trim())
        .map_err(|e| UpdateError::SignatureInvalid(format!("public key: {e}")))?;
    let signature = minisign_verify::Signature::decode(signature.trim())
        .map_err(|e| UpdateError::SignatureInvalid(format!("signature: {e}")))?;
    key.verify(data, &signature, false)
        .map_err(|e| UpdateError::SignatureInvalid(e.to_string()))
}

/// The digest `SHA256SUMS` lists for the file `name` (`<hex>  <name>` lines, `sha256sum`'s
/// format; a binary-mode `*` before the name is accepted).
pub fn expected_digest(sums: &str, name: &str) -> Result<[u8; 32], UpdateError> {
    sums.lines()
        .filter_map(|line| {
            let (hex, file) = line.trim_end().split_once(char::is_whitespace)?;
            let file = file.trim_start();
            (file.strip_prefix('*').unwrap_or(file) == name).then_some(hex)
        })
        .find_map(parse_hex)
        .ok_or_else(|| UpdateError::ChecksumMissing(name.to_string()))
}

fn parse_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: &str = include_str!("../testdata/test.pub");
    const SUMS: &str = include_str!("../testdata/SHA256SUMS");
    const SIGNATURE: &str = include_str!("../testdata/SHA256SUMS.minisig");

    #[test]
    fn the_test_key_signature_verifies() {
        verify_signature(TEST_KEY, SUMS.as_bytes(), SIGNATURE).unwrap();
    }

    #[test]
    fn a_changed_file_or_another_key_is_refused() {
        let tampered = SUMS.replacen('0', "1", 1).replacen('a', "b", 1);
        assert!(matches!(
            verify_signature(TEST_KEY, tampered.as_bytes(), SIGNATURE),
            Err(UpdateError::SignatureInvalid(_))
        ));
        // The real update key did not sign the test file.
        assert!(matches!(
            verify_signature(UPDATE_PUBLIC_KEY, SUMS.as_bytes(), SIGNATURE),
            Err(UpdateError::SignatureInvalid(_))
        ));
        assert!(verify_signature(TEST_KEY, SUMS.as_bytes(), "not a signature").is_err());
    }

    #[test]
    fn the_built_in_key_is_the_release_key() {
        assert!(UPDATE_PUBLIC_KEY.contains("26F6B339156EB148"));
        minisign_verify::PublicKey::decode(UPDATE_PUBLIC_KEY.trim()).unwrap();
    }

    #[test]
    fn checksum_lines_are_parsed() {
        let sums = "\
0000000000000000000000000000000000000000000000000000000000000001  a.exe
00000000000000000000000000000000000000000000000000000000000000ff *b.dmg
short  c.AppImage
";
        assert_eq!(expected_digest(sums, "a.exe").unwrap()[31], 1);
        assert_eq!(expected_digest(sums, "b.dmg").unwrap()[31], 0xff);
        assert_eq!(
            expected_digest(sums, "c.AppImage"),
            Err(UpdateError::ChecksumMissing("c.AppImage".into()))
        );
        assert!(expected_digest(sums, "a.ex").is_err());
    }
}
