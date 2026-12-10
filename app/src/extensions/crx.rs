//! Reading what the Chrome Web Store sends: CRX3 packages, and the zip inside.

use std::{
    fs,
    io::{self, Write as _},
    path::Path,
};

use flate2::{read::DeflateDecoder, Crc};
use ring::signature::{UnparsedPublicKey, RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY};
use sha2::{Digest as _, Sha256};

use super::clean_path;

/// What a CRX3 signature covers, ahead of the lengths and the archive.
const SIGNATURE_CONTEXT: &[u8] = b"CRX3 SignedData\x00";
/// The most a package may unpack to, and the most files it may have.
const MAX_UNPACKED: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FILES: usize = 100_000;

/// The extension id Chromium derives from a public key.
pub(super) fn id_of_key(der: &[u8]) -> String {
    Sha256::digest(der)[..16]
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|digit| char::from(b'a' + digit))
        .collect()
}

/// Reads a protobuf varint, moving `at` past it.
fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The length-delimited fields of a protobuf message, as (number, bytes).
fn fields(message: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < message.len() {
        let tag = varint(message, &mut at)?;
        match tag & 7 {
            0 => {
                varint(message, &mut at)?;
            }
            2 => {
                let length = varint(message, &mut at)? as usize;
                let end = at.checked_add(length)?;
                found.push((tag >> 3, message.get(at..end)?));
                at = end;
            }
            _ => return None,
        }
    }
    Some(found)
}

fn field<'a>(message: &[(u64, &'a [u8])], number: u64) -> Option<&'a [u8]> {
    message
        .iter()
        .find(|(found, _)| *found == number)
        .map(|(_, bytes)| *bytes)
}

/// One DER element at the start of `bytes`: its tag, its contents, and what
/// follows it.
fn der(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let digits = usize::from(first & 0x7f);
        if digits == 0 || digits > 4 {
            return None;
        }
        let (digits, rest) = rest.split_at_checked(digits)?;
        let length = digits
            .iter()
            .fold(0, |length, digit| length << 8 | usize::from(*digit));
        (length, rest)
    };
    let (content, rest) = rest.split_at_checked(length)?;
    Some((tag, content, rest))
}

/// The RSA key inside a public key in the form CRX files carry it, a DER
/// SubjectPublicKeyInfo, as the bare form `ring` reads.
fn rsa_key_of(public_key: &[u8]) -> Option<&[u8]> {
    const SEQUENCE: u8 = 0x30;
    const BIT_STRING: u8 = 0x03;
    const OBJECT_ID: u8 = 0x06;
    // 1.2.840.113549.1.1.1, rsaEncryption.
    const RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    let (SEQUENCE, info, _) = der(public_key)? else {
        return None;
    };
    let (SEQUENCE, algorithm, rest) = der(info)? else {
        return None;
    };
    let (OBJECT_ID, RSA_ENCRYPTION, _) = der(algorithm)? else {
        return None;
    };
    let (BIT_STRING, key, _) = der(rest)? else {
        return None;
    };
    key.strip_prefix(&[0])
}

/// Checks a package's RSA signature: over the context, the length of the
/// signed header, the signed header, and the archive.
fn signature_holds(public_key: &[u8], signature: &[u8], signed: &[u8], archive: &[u8]) -> bool {
    let Some(key) = rsa_key_of(public_key) else {
        return false;
    };
    let Ok(length) = u32::try_from(signed.len()) else {
        return false;
    };
    let message = [SIGNATURE_CONTEXT, &length.to_le_bytes(), signed, archive].concat();
    // Web Store keys from the first years are 1024 bits, LastPass's among them,
    // and Chromium takes those.
    UnparsedPublicKey::new(&RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY, key)
        .verify(&message, signature)
        .is_ok()
}

/// Splits a CRX3 package into the extension's public key and its zip, checking
/// that it is the package asked for and that the holder of that key signed it.
/// An id is the hash of a key, so a package that passes cannot have been
/// changed, whoever handled it on the way.
pub(super) fn open_crx<'a>(crx: &'a [u8], id: &str) -> Result<(&'a [u8], &'a [u8]), String> {
    const CRX_PROOF_RSA: u64 = 2;
    const CRX_SIGNED_DATA: u64 = 10000;
    const SIGNED_CRX_ID: u64 = 1;
    const PROOF_KEY: u64 = 1;
    const PROOF_SIGNATURE: u64 = 2;
    let bad = || "the download is not a valid extension package".to_string();
    if crx.get(..4) != Some(b"Cr24") || crx.get(4..8) != Some(&3u32.to_le_bytes()) {
        return Err(bad());
    }
    let length: [u8; 4] = crx
        .get(8..12)
        .ok_or_else(bad)?
        .try_into()
        .map_err(|_| bad())?;
    let end = 12 + u32::from_le_bytes(length) as usize;
    let header = fields(crx.get(12..end).ok_or_else(bad)?).ok_or_else(bad)?;
    let signed = field(&header, CRX_SIGNED_DATA).ok_or_else(bad)?;
    let declared = fields(signed)
        .and_then(|data| field(&data, SIGNED_CRX_ID))
        .ok_or_else(bad)?;
    let (key, signature) = header
        .iter()
        .filter(|(number, _)| *number == CRX_PROOF_RSA)
        .filter_map(|(_, proof)| {
            let proof = fields(proof)?;
            Some((field(&proof, PROOF_KEY)?, field(&proof, PROOF_SIGNATURE)?))
        })
        .find(|(key, _)| Sha256::digest(key)[..16] == *declared)
        .ok_or_else(bad)?;
    if id_of_key(key) != id {
        return Err("the download is a different extension from the one asked for".into());
    }
    let archive = &crx[end..];
    if !signature_holds(key, signature, signed, archive) {
        return Err("the download's signature does not match its contents".into());
    }
    Ok((key, archive))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    let end = at.checked_add(2)?;
    let bytes: [u8; 2] = bytes.get(at..end)?.try_into().ok()?;
    Some(usize::from(u16::from_le_bytes(bytes)))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    let bytes: [u8; 4] = bytes.get(at..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

const END_SIGNATURE: &[u8] = b"PK\x05\x06";
const ENTRY_SIGNATURE: u32 = 0x0201_4b50;
const LOCAL_SIGNATURE: u32 = 0x0403_4b50;
const END_SIZE: usize = 22;
const ENTRY_SIZE: usize = 46;
const LOCAL_SIZE: usize = 30;
const FILE_KIND: u32 = 0o170000;
const REGULAR_FILE: u32 = 0o100000;
const DIRECTORY: u32 = 0o040000;
const SYMBOLIC_LINK: u32 = 0o120000;
const METHOD_STORED: usize = 0;
const METHOD_DEFLATE: usize = 8;

struct ZipEntry {
    path: String,
    is_dir: bool,
    flags: usize,
    method: usize,
    crc32: u32,
    compressed_size: usize,
    local_header_offset: usize,
}

fn parse_central_directory(zip: &[u8], limit: u64) -> Result<(usize, Vec<ZipEntry>), String> {
    let bad = || "the package could not be unpacked".to_string();
    if zip.len() < END_SIZE {
        return Err(bad());
    }

    let search_from = zip.len().saturating_sub(END_SIZE + usize::from(u16::MAX));
    let search_to = zip.len() - END_SIZE;
    let end = (search_from..=search_to)
        .rev()
        .find(|&pos| {
            zip.get(pos..pos + END_SIGNATURE.len()) == Some(END_SIGNATURE)
                && u16_at(zip, pos + 20)
                    .and_then(|comment_len| pos.checked_add(END_SIZE)?.checked_add(comment_len))
                    == Some(zip.len())
        })
        .ok_or_else(bad)?;

    let disk = u16_at(zip, end + 4).ok_or_else(bad)?;
    let cd_disk = u16_at(zip, end + 6).ok_or_else(bad)?;
    let entries_on_disk = u16_at(zip, end + 8).ok_or_else(bad)?;
    let count = u16_at(zip, end + 10).ok_or_else(bad)?;
    let cd_size_u32 = u32_at(zip, end + 12).ok_or_else(bad)?;
    let cd_offset_u32 = u32_at(zip, end + 16).ok_or_else(bad)?;
    if disk != 0 || cd_disk != 0 || entries_on_disk != count {
        return Err(bad());
    }
    // Past what a plain zip can say, which no extension package needs.
    if count == usize::from(u16::MAX)
        || count > MAX_FILES
        || cd_size_u32 == u32::MAX
        || cd_offset_u32 == u32::MAX
    {
        return Err("the package is too large".into());
    }
    let cd_size = usize::try_from(cd_size_u32).map_err(|_| bad())?;
    let cd_offset = usize::try_from(cd_offset_u32).map_err(|_| bad())?;
    if cd_offset.checked_add(cd_size) != Some(end) || count.saturating_mul(ENTRY_SIZE) > cd_size {
        return Err(bad());
    }

    let mut entries = Vec::with_capacity(count);
    let mut total: u64 = 0;
    let mut at = cd_offset;
    for _ in 0..count {
        if at
            .checked_add(ENTRY_SIZE)
            .is_none_or(|entry_end| entry_end > end)
        {
            return Err(bad());
        }
        if u32_at(zip, at) != Some(ENTRY_SIGNATURE) {
            return Err(bad());
        }
        let flags = u16_at(zip, at + 8).ok_or_else(bad)?;
        let method = u16_at(zip, at + 10).ok_or_else(bad)?;
        let crc32 = u32_at(zip, at + 16).ok_or_else(bad)?;
        let compressed_size_u32 = u32_at(zip, at + 20).ok_or_else(bad)?;
        let size = u32_at(zip, at + 24).ok_or_else(bad)?;
        let name_length = u16_at(zip, at + 28).ok_or_else(bad)?;
        let extra_length = u16_at(zip, at + 30).ok_or_else(bad)?;
        let comment_length = u16_at(zip, at + 32).ok_or_else(bad)?;
        let attributes = u32_at(zip, at + 38).ok_or_else(bad)?;
        let local_header_offset_u32 = u32_at(zip, at + 42).ok_or_else(bad)?;

        let name_at = at + ENTRY_SIZE;
        let name_end = name_at.checked_add(name_length).ok_or_else(bad)?;
        let next_at = name_end
            .checked_add(extra_length)
            .and_then(|n| n.checked_add(comment_length))
            .ok_or_else(bad)?;
        if next_at > end {
            return Err(bad());
        }
        let name = zip.get(name_at..name_end).ok_or_else(bad)?;
        let name = std::str::from_utf8(name).map_err(|_| bad())?;
        let Some(path) = clean_path(name.trim_end_matches('/')) else {
            return Err(format!("the package has an unsafe file name ({name})"));
        };
        let file_kind = (attributes >> 16) & FILE_KIND;
        if file_kind == SYMBOLIC_LINK {
            return Err("it contains a symbolic link".into());
        }
        if file_kind != 0 && file_kind != REGULAR_FILE && file_kind != DIRECTORY {
            return Err("it contains an unsupported file type".into());
        }
        total = total.saturating_add(u64::from(size));
        if total > limit {
            return Err("the package is too large".into());
        }
        let compressed_size = usize::try_from(compressed_size_u32).map_err(|_| bad())?;
        let local_header_offset = usize::try_from(local_header_offset_u32).map_err(|_| bad())?;
        entries.push(ZipEntry {
            path,
            is_dir: name.ends_with('/') || file_kind == DIRECTORY,
            flags,
            method,
            crc32,
            compressed_size,
            local_header_offset,
        });
        at = next_at;
    }
    if at != end {
        return Err(bad());
    }
    Ok((cd_offset, entries))
}

/// Reads a zip's table of contents and refuses it if unpacking could leave
/// the folder or fill the disk: names that climb out, non-regular entries
/// (such as symbolic links or FIFOs), malformed headers, and more than any
/// extension needs.
pub(super) fn check_zip(zip: &[u8]) -> Result<(), String> {
    parse_central_directory(zip, MAX_UNPACKED).map(|_| ())
}

fn copy_limited(
    mut reader: impl io::Read,
    dest: &mut fs::File,
    written: &mut u64,
    limit: u64,
) -> Result<u32, String> {
    let mut crc = Crc::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let remaining = limit.saturating_sub(*written);
        let max_read = remaining.saturating_add(1).min(buf.len() as u64) as usize;
        let n = match reader.read(&mut buf[..max_read]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("the package could not be unpacked".into()),
        };
        *written = written.saturating_add(n as u64);
        if *written > limit {
            return Err("the package is too large".into());
        }
        crc.update(&buf[..n]);
        dest.write_all(&buf[..n])
            .map_err(|error| error.to_string())?;
    }
    Ok(crc.sum())
}

fn unpack_zip_with_limit(zip: &[u8], into: &Path, limit: u64) -> Result<(), String> {
    let bad = || "the package could not be unpacked".to_string();
    let (cd_offset, entries) = parse_central_directory(zip, limit)?;
    fs::create_dir_all(into).map_err(|error| error.to_string())?;

    let mut written: u64 = 0;
    for entry in entries {
        if entry.flags & 1 != 0 {
            return Err(bad());
        }
        let local = entry.local_header_offset;
        if local
            .checked_add(LOCAL_SIZE)
            .is_none_or(|local_end| local_end > cd_offset)
        {
            return Err(bad());
        }
        if u32_at(zip, local) != Some(LOCAL_SIGNATURE) {
            return Err(bad());
        }
        let local_name_len = u16_at(zip, local + 26).ok_or_else(bad)?;
        let local_extra_len = u16_at(zip, local + 28).ok_or_else(bad)?;
        let data_start = local
            .checked_add(LOCAL_SIZE)
            .and_then(|n| n.checked_add(local_name_len))
            .and_then(|n| n.checked_add(local_extra_len))
            .ok_or_else(bad)?;
        let data_end = data_start
            .checked_add(entry.compressed_size)
            .ok_or_else(bad)?;
        if data_end > cd_offset {
            return Err(bad());
        }

        let dest_path = into.join(&entry.path);
        if entry.is_dir {
            fs::create_dir_all(&dest_path).map_err(|error| error.to_string())?;
            continue;
        }
        if entry.method != METHOD_STORED && entry.method != METHOD_DEFLATE {
            return Err(bad());
        }
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let data = zip.get(data_start..data_end).ok_or_else(bad)?;
        let mut file = fs::File::create(&dest_path).map_err(|error| error.to_string())?;
        let actual_crc = match entry.method {
            METHOD_STORED => copy_limited(data, &mut file, &mut written, limit)?,
            METHOD_DEFLATE => {
                let mut decoder = DeflateDecoder::new(data);
                copy_limited(&mut decoder, &mut file, &mut written, limit)?
            }
            _ => return Err(bad()),
        };
        if actual_crc != entry.crc32 {
            return Err(bad());
        }
    }
    Ok(())
}

/// Validates and unpacks a zip archive in-process, enforcing path safety,
/// regular-file/directory modes, streaming size limits, and CRC-32 checks.
pub(super) fn unpack_zip(zip: &[u8], into: &Path) -> Result<(), String> {
    unpack_zip_with_limit(zip, into, MAX_UNPACKED)
}

#[cfg(test)]
mod tests {
    use rsa::{pkcs8::EncodePublicKey as _, traits::SignatureScheme as _, Pkcs1v15Sign};

    use super::*;

    fn field(number: u32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut tag = number << 3 | 2;
        while tag >= 0x80 {
            out.push((tag & 0x7f) as u8 | 0x80);
            tag >>= 7;
        }
        out.push(tag as u8);
        let mut length = body.len();
        while length >= 0x80 {
            out.push((length & 0x7f) as u8 | 0x80);
            length >>= 7;
        }
        out.push(length as u8);
        out.extend_from_slice(body);
        out
    }

    struct Publisher {
        private: rsa::RsaPrivateKey,
        public_key: Vec<u8>,
    }

    impl Publisher {
        fn new(bits: usize) -> Self {
            let private = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), bits).unwrap();
            let public_key = private
                .to_public_key()
                .to_public_key_der()
                .unwrap()
                .into_vec();
            Self {
                private,
                public_key,
            }
        }

        fn id(&self) -> String {
            id_of_key(&self.public_key)
        }

        /// A package as the Web Store builds one: a signed header naming the
        /// extension, and a proof over that and the archive.
        fn package(&self, archive: &[u8]) -> Vec<u8> {
            let crx_id = &Sha256::digest(&self.public_key)[..16];
            let signed = field(1, crx_id);
            let message = [
                SIGNATURE_CONTEXT,
                &(signed.len() as u32).to_le_bytes(),
                &signed,
                archive,
            ]
            .concat();
            let signature = Pkcs1v15Sign::new::<Sha256>()
                .sign(
                    None::<&mut rand::rngs::ThreadRng>,
                    &self.private,
                    &Sha256::digest(&message),
                )
                .unwrap();
            let proof = [field(1, &self.public_key), field(2, &signature)].concat();
            let header = [field(2, &proof), field(10000, &signed)].concat();
            let mut crx = b"Cr24".to_vec();
            crx.extend(3u32.to_le_bytes());
            crx.extend((header.len() as u32).to_le_bytes());
            crx.extend(&header);
            crx.extend(archive);
            crx
        }
    }

    #[test]
    fn a_signed_package_opens_as_the_extension_asked_for() {
        let publisher = Publisher::new(2048);
        let crx = publisher.package(b"archive");
        let (key, archive) = open_crx(&crx, &publisher.id()).unwrap();
        assert_eq!(key, publisher.public_key);
        assert_eq!(archive, b"archive");
        assert!(open_crx(&crx, "odlameecjipmbmbejkplpemijjgpljce").is_err());
        assert!(open_crx(b"not a package", &publisher.id()).is_err());
    }

    #[test]
    fn a_changed_archive_breaks_the_signature() {
        let publisher = Publisher::new(2048);
        let mut crx = publisher.package(b"archive");
        *crx.last_mut().unwrap() ^= 1;
        let error = open_crx(&crx, &publisher.id()).unwrap_err();
        assert!(error.contains("signature"), "{error}");
    }

    #[test]
    fn a_changed_header_breaks_the_signature() {
        let publisher = Publisher::new(2048);
        let crx = publisher.package(b"archive");
        // Its last byte before the archive is the end of the signed id.
        let mut tampered = crx.clone();
        let end = tampered.len() - b"archive".len();
        tampered[end - 1] ^= 1;
        assert!(open_crx(&tampered, &publisher.id()).is_err());
    }

    #[test]
    fn a_new_signature_cannot_pass_for_the_real_publisher() {
        let (real, forger) = (Publisher::new(2048), Publisher::new(2048));
        let forged = forger.package(b"archive");
        assert!(open_crx(&forged, &real.id()).is_err());
    }

    #[test]
    fn a_proof_with_the_right_key_and_someone_elses_signature_fails() {
        let (real, forger) = (Publisher::new(2048), Publisher::new(2048));
        let genuine = real.package(b"archive");
        let forged_archive = b"evil".as_slice();
        // The real key and id, but signed by someone else.
        let crx_id = &Sha256::digest(&real.public_key)[..16];
        let signed = field(1, crx_id);
        let message = [
            SIGNATURE_CONTEXT,
            &(signed.len() as u32).to_le_bytes(),
            &signed,
            forged_archive,
        ]
        .concat();
        let signature = Pkcs1v15Sign::new::<Sha256>()
            .sign(
                None::<&mut rand::rngs::ThreadRng>,
                &forger.private,
                &Sha256::digest(&message),
            )
            .unwrap();
        let proof = [field(1, &real.public_key), field(2, &signature)].concat();
        let header = [field(2, &proof), field(10000, &signed)].concat();
        let mut crx = b"Cr24".to_vec();
        crx.extend(3u32.to_le_bytes());
        crx.extend((header.len() as u32).to_le_bytes());
        crx.extend(&header);
        crx.extend(forged_archive);
        assert!(open_crx(&genuine, &real.id()).is_ok());
        let error = open_crx(&crx, &real.id()).unwrap_err();
        assert!(error.contains("signature"), "{error}");
    }

    #[test]
    fn an_old_short_key_still_counts() {
        let publisher = Publisher::new(1024);
        let crx = publisher.package(b"archive");
        assert!(open_crx(&crx, &publisher.id()).is_ok());
    }

    #[test]
    fn a_key_that_is_not_rsa_never_verifies() {
        assert!(!signature_holds(b"public-key", b"sig", b"signed", b"zip"));
        assert_eq!(rsa_key_of(&[]), None);
        // The right shape, an EC algorithm.
        let spki = [
            0x30, 0x0e, 0x30, 0x09, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x03,
            0x01, 0x00,
        ];
        assert_eq!(rsa_key_of(&spki), None);
    }

    /// A zip with no file data: only the table of contents is read.
    fn zip(entries: &[(&str, u32, u32)]) -> Vec<u8> {
        let mut table = Vec::new();
        for (name, size, attributes) in entries {
            table.extend(0x0201_4b50u32.to_le_bytes());
            table.extend([0; 20]);
            table.extend(size.to_le_bytes());
            table.extend((name.len() as u16).to_le_bytes());
            table.extend([0; 8]);
            table.extend(attributes.to_le_bytes());
            table.extend([0; 4]);
            table.extend(name.as_bytes());
        }
        let mut out = table.clone();
        out.extend(b"PK\x05\x06");
        out.extend([0; 4]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((table.len() as u32).to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend([0; 2]);
        out
    }

    #[test]
    fn an_ordinary_zip_passes() {
        let plain = 0o100644u32 << 16;
        let folder = 0o040755u32 << 16;
        assert_eq!(
            check_zip(&zip(&[
                ("manifest.json", 100, plain),
                ("js/", 0, folder),
                ("js/a.js", 100, plain),
            ])),
            Ok(())
        );
    }

    #[test]
    fn a_zip_cannot_climb_out_of_its_folder() {
        for name in [
            "../evil",
            "a/../../evil",
            "/etc/evil",
            "a\\..\\evil",
            "..\\evil",
        ] {
            assert!(check_zip(&zip(&[(name, 1, 0)])).is_err(), "{name}");
        }
    }

    #[test]
    fn a_zip_cannot_hold_a_symbolic_link() {
        let link = 0o120777u32 << 16;
        let error = check_zip(&zip(&[("link", 10, link)])).unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");
    }

    #[test]
    fn a_zip_cannot_claim_more_than_the_disk_should_hold() {
        let large = (u32::MAX, 0);
        let entries = [
            ("a", large.0, large.1),
            ("b", large.0, large.1),
            ("c", large.0, large.1),
        ];
        assert!(check_zip(&zip(&entries)).is_err());
    }

    #[test]
    fn junk_is_not_a_zip() {
        assert!(check_zip(b"not a zip").is_err());
        assert!(check_zip(b"").is_err());
        let mut cut = zip(&[("manifest.json", 1, 0)]);
        cut.drain(..10);
        assert!(check_zip(&cut).is_err());
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("orbit-crx-{name}-{}-{n}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        dir
    }

    struct RealEntry<'a> {
        name: &'a str,
        body: &'a [u8],
        method: u16,
        attributes: u32,
        declared_size: Option<u32>,
        crc_override: Option<u32>,
    }

    fn build_zip(entries: &[RealEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for entry in entries {
            let mut crc = Crc::new();
            crc.update(entry.body);
            let crc32 = entry.crc_override.unwrap_or_else(|| crc.sum());
            let compressed = match entry.method {
                0 => entry.body.to_vec(),
                8 => {
                    let mut encoder = flate2::write::DeflateEncoder::new(
                        Vec::new(),
                        flate2::Compression::default(),
                    );
                    encoder.write_all(entry.body).unwrap();
                    encoder.finish().unwrap()
                }
                other => panic!("unsupported test method {other}"),
            };
            let declared_size = entry.declared_size.unwrap_or(entry.body.len() as u32);
            let local_offset = out.len() as u32;

            out.extend(LOCAL_SIGNATURE.to_le_bytes());
            out.extend(20u16.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(entry.method.to_le_bytes());
            out.extend([0; 4]);
            out.extend(crc32.to_le_bytes());
            out.extend((compressed.len() as u32).to_le_bytes());
            out.extend(declared_size.to_le_bytes());
            out.extend((entry.name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(entry.name.as_bytes());
            out.extend(&compressed);

            cd.extend(ENTRY_SIGNATURE.to_le_bytes());
            cd.extend(((3u16 << 8) | 20).to_le_bytes());
            cd.extend(20u16.to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(entry.method.to_le_bytes());
            cd.extend([0; 4]);
            cd.extend(crc32.to_le_bytes());
            cd.extend((compressed.len() as u32).to_le_bytes());
            cd.extend(declared_size.to_le_bytes());
            cd.extend((entry.name.len() as u16).to_le_bytes());
            cd.extend([0; 8]);
            cd.extend(entry.attributes.to_le_bytes());
            cd.extend(local_offset.to_le_bytes());
            cd.extend(entry.name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend(&cd);
        out.extend(END_SIGNATURE);
        out.extend([0; 4]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((cd.len() as u32).to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    #[test]
    fn fake_trailing_eocd_inside_comment_is_rejected() {
        let mut fake_eocd = END_SIGNATURE.to_vec();
        fake_eocd.extend([0; 18]);

        // Fake 0-entry EOCD + 1-byte pad inside a real EOCD comment cannot hide
        // an unsafe entry in the real central directory.
        let mut padded = zip(&[("../evil", 10, REGULAR_FILE << 16)]);
        let len = padded.len();
        padded[len - 2..].copy_from_slice(&((fake_eocd.len() + 1) as u16).to_le_bytes());
        padded.extend(&fake_eocd);
        padded.push(b'x');
        assert!(check_zip(&padded).is_err());

        // Fake 0-entry EOCD flush at the end of a comment fails cd_offset + cd_size == end.
        let mut flush = zip(&[("manifest.json", 10, REGULAR_FILE << 16)]);
        let len = flush.len();
        flush[len - 2..].copy_from_slice(&(fake_eocd.len() as u16).to_le_bytes());
        flush.extend(&fake_eocd);
        assert!(check_zip(&flush).is_err());

        // Trailing garbage past the declared comment length is rejected.
        let mut trailing = zip(&[("manifest.json", 10, REGULAR_FILE << 16)]);
        trailing.push(0);
        assert!(check_zip(&trailing).is_err());
    }

    #[test]
    fn spoofed_size_zip_bomb_is_rejected_while_streaming() {
        let payload = vec![b'A'; 4096];
        let bomb = build_zip(&[RealEntry {
            name: "bomb.js",
            body: &payload,
            method: 8,
            attributes: (REGULAR_FILE | 0o644) << 16,
            declared_size: Some(0),
            crc_override: None,
        }]);
        assert!(check_zip(&bomb).is_ok());

        let dir = scratch("bomb");
        let error = unpack_zip_with_limit(&bomb, &dir, 1024).unwrap_err();
        fs::remove_dir_all(&dir).ok();
        assert!(error.contains("too large"), "{error}");
    }

    #[test]
    fn a_zip_rejects_symlink_and_fifo_entries() {
        let symlink = 0o120000u32 << 16;
        let error = check_zip(&zip(&[("link", 0, symlink)])).unwrap_err();
        assert!(error.contains("symbolic link"), "{error}");

        let fifo = 0o010000u32 << 16;
        assert!(check_zip(&zip(&[("pipe", 0, fifo)])).is_err());

        let char_dev = 0o020000u32 << 16;
        assert!(check_zip(&zip(&[("tty", 0, char_dev)])).is_err());

        let block_dev = 0o060000u32 << 16;
        assert!(check_zip(&zip(&[("disk", 0, block_dev)])).is_err());

        let socket = 0o140000u32 << 16;
        assert!(check_zip(&zip(&[("sock", 0, socket)])).is_err());
    }

    #[test]
    fn stored_and_deflate_zip_unpacks_nested_dirs_and_verifies_crc() {
        let manifest = br#"{"manifest_version":3,"name":"Test"}"#;
        let script = b"console.log('hello');\n".repeat(64);
        let archive = build_zip(&[
            RealEntry {
                name: "js/",
                body: b"",
                method: 0,
                attributes: (DIRECTORY | 0o755) << 16,
                declared_size: None,
                crc_override: None,
            },
            RealEntry {
                name: "manifest.json",
                body: manifest,
                method: 0,
                attributes: (REGULAR_FILE | 0o644) << 16,
                declared_size: None,
                crc_override: None,
            },
            RealEntry {
                name: "js/deep/content.js",
                body: &script,
                method: 8,
                attributes: (REGULAR_FILE | 0o644) << 16,
                declared_size: None,
                crc_override: None,
            },
        ]);

        let dir = scratch("valid");
        unpack_zip(&archive, &dir).unwrap();
        assert!(dir.join("js").is_dir());
        assert_eq!(fs::read(dir.join("manifest.json")).unwrap(), manifest);
        assert_eq!(fs::read(dir.join("js/deep/content.js")).unwrap(), script);
        fs::remove_dir_all(&dir).ok();

        let bad_crc = build_zip(&[RealEntry {
            name: "js/deep/content.js",
            body: &script,
            method: 8,
            attributes: (REGULAR_FILE | 0o644) << 16,
            declared_size: None,
            crc_override: Some(0xdead_beef),
        }]);
        let bad_dir = scratch("bad-crc");
        assert!(unpack_zip(&bad_crc, &bad_dir).is_err());
        fs::remove_dir_all(&bad_dir).ok();
    }

    #[test]
    fn a_zip_rejects_drive_prefix_entries() {
        for name in ["D:/evil.txt", "C:evil.txt"] {
            assert!(check_zip(&zip(&[(name, 1, 0)])).is_err(), "{name}");

            let archive = build_zip(&[RealEntry {
                name,
                body: b"evil",
                method: 0,
                attributes: (REGULAR_FILE | 0o644) << 16,
                declared_size: None,
                crc_override: None,
            }]);
            assert!(check_zip(&archive).is_err(), "{name}");

            let dir = scratch("drive-prefix");
            let error = unpack_zip(&archive, &dir).unwrap_err();
            assert!(error.contains("unsafe file name"), "{name}: {error}");
            assert!(!dir.exists(), "{name} should not create output dir");
            fs::remove_dir_all(&dir).ok();
        }
    }
}
