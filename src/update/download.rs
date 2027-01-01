use num_traits::ToPrimitive;

use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{Package, Release, agent, asset_url};

pub(crate) fn parse_integrity(tsv: &str, archive: &str) -> Result<(String, u64), String> {
    let line = tsv
        .lines()
        .map(|entry| entry.trim_end_matches('\r'))
        .find(|entry| !entry.is_empty())
        .ok_or("integrity file is empty")?;
    let fields: Vec<&str> = line.split('\t').collect();
    let [hash, size, name] = fields[..] else {
        return Err(format!(
            "integrity row has {} fields, expected 3",
            fields.len()
        ));
    };
    if name != archive {
        return Err(format!("integrity row names {name}, expected {archive}"));
    }
    let hash = hash.trim().to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("integrity hash is not 64 hex characters".into());
    }
    let size: u64 = size
        .trim()
        .parse()
        .ok()
        .filter(|parsed| *parsed > 0)
        .ok_or_else(|| format!("integrity size {size} is not a positive number"))?;
    Ok((hash, size))
}

pub(crate) fn download(
    release: &Release,
    package: Package,
    staging: &Path,
    progress: &dyn Fn(f32),
) -> Result<PathBuf, String> {
    let archive = package.asset(&release.tag_name);
    let integrity = package.integrity(&release.tag_name);
    let agent = agent();
    let tsv = agent
        .get(asset_url(release, &integrity)?)
        .call()
        .map_err(|err| {
            format!("download {integrity}: {err}. Check your connection and try again.")
        })?
        .body_mut()
        .read_to_string()
        .map_err(|err| {
            format!("read downloaded integrity file {integrity}: {err}. Try the update again.")
        })?;
    let (hash, size) = parse_integrity(&tsv, &archive)?;
    if staging.exists() {
        std::fs::remove_dir_all(staging).map_err(|err| {
            format!(
                "clear update staging folder {}: {err}. Check that the folder is writable.",
                staging.display()
            )
        })?;
    }
    std::fs::create_dir_all(staging).map_err(|err| {
        format!(
            "create update staging folder {}: {err}. Check that the folder is writable.",
            staging.display()
        )
    })?;
    let path = staging.join(&archive);
    let mut response = agent
        .get(asset_url(release, &archive)?)
        .call()
        .map_err(|err| {
            format!("download {archive}: {err}. Check your connection and try again.")
        })?;
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(size.saturating_add(1))
        .reader();
    let result = write_and_verify(&mut reader, &path, &archive, size, &hash, progress);
    if result.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    result?;
    Ok(path)
}

fn write_and_verify<Reader: Read>(
    reader: &mut Reader,
    path: &Path,
    archive: &str,
    size: u64,
    hash: &str,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let mut file = File::create(path).map_err(|err| {
        format!(
            "create update file {}: {err}. Check that the folder is writable.",
            path.display()
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let len = reader.read(&mut buf).map_err(|err| {
            format!(
                "read download stream for {archive}: {err}. Check your connection and try again."
            )
        })?;
        if len == 0 {
            break;
        }
        file.write_all(&buf[..len]).map_err(|err| {
            format!(
                "write update file {}: {err}. Check available disk space and folder permissions.",
                path.display()
            )
        })?;
        hasher.update(&buf[..len]);
        total += u64::try_from(len).expect("the read count is at most the download buffer length");
        progress(
            (total.to_f32().expect("u64 byte counts fit the f32 range")
                / size.to_f32().expect("u64 byte counts fit the f32 range"))
            .min(1.0),
        );
    }
    file.flush().map_err(|err| {
        format!(
            "flush update file {}: {err}. Check available disk space and try again.",
            path.display()
        )
    })?;
    if total != size {
        return Err(format!("{archive} is {total} bytes, expected {size}"));
    }
    let actual = hasher
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
            hex
        });
    if actual != hash {
        return Err(format!("{archive} sha256 {actual} does not match {hash}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{check, testing::scratch};
    use crate::version::Channel;

    #[test]
    fn integrity_rows() {
        let hash = "a".repeat(64);
        let tsv = format!("{hash}\t1234\tapp.zip\n{}\t5\tapp.exe\n", "b".repeat(64));
        assert_eq!(parse_integrity(&tsv, "app.zip"), Ok((hash.clone(), 1234)));
        assert!(parse_integrity(&tsv, "other.zip").is_err());
        assert!(parse_integrity("", "app.zip").is_err());
        assert!(parse_integrity(&format!("{hash}\t0\tapp.zip"), "app.zip").is_err());
        assert!(parse_integrity("xyz\t5\tapp.zip", "app.zip").is_err());
        assert!(parse_integrity(&format!("{hash}\t5"), "app.zip").is_err());
    }

    #[test]
    fn write_and_verify_rejects_mismatched_size_or_hash() {
        let dir = scratch("verify");
        let path = dir.join("app.zip");
        let payload = b"hello world";
        let expected_hash = Sha256::digest(payload)
            .iter()
            .fold(String::new(), |mut hex, byte| {
                write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
                hex
            });
        let mut ok_reader: &[u8] = payload;
        write_and_verify(
            &mut ok_reader,
            &path,
            "app.zip",
            u64::try_from(payload.len()).expect("small slice len fits u64"),
            &expected_hash,
            &|_| {},
        )
        .unwrap();

        let mut bad_hash: &[u8] = payload;
        let err = write_and_verify(
            &mut bad_hash,
            &path,
            "app.zip",
            u64::try_from(payload.len()).expect("small slice len fits u64"),
            &"0".repeat(64),
            &|_| {},
        )
        .unwrap_err();
        assert!(err.contains("does not match"));

        let mut bad_size: &[u8] = payload;
        let err = write_and_verify(&mut bad_size, &path, "app.zip", 99, &expected_hash, &|_| {})
            .unwrap_err();
        assert!(err.contains("expected 99"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "downloads the latest release from GitHub"]
    fn downloads_and_verifies_a_real_release() {
        let release = check("v2000.1.1.0", Channel::Release)
            .expect("the releases API answers")
            .expect("a release with assets for this platform");
        let staging = scratch("download");
        let archive = download(&release, Package::Archive, &staging, &|_| {})
            .expect("download passes the integrity check");
        assert!(archive.metadata().unwrap().len() > 100_000);
        let _ = std::fs::remove_dir_all(&staging);
    }
}
