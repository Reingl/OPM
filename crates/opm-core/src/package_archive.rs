use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use tar::{Builder, EntryType, Header};

#[derive(Debug, Clone)]
pub struct PackageArchive {
    pub archive_path: PathBuf,
    pub checksum_path: PathBuf,
    pub sha256: String,
    pub size: u64,
}

pub fn build_package_archive(
    payload_dir: &Path,
    output_dir: &Path,
    package_name: &str,
    version: &str,
    operating_system: &str,
    architecture: &str,
) -> Result<PackageArchive, String> {
    validate_component(package_name)?;
    validate_component(version)?;
    validate_component(operating_system)?;
    validate_component(architecture)?;

    let metadata = fs::symlink_metadata(payload_dir)
        .map_err(|e| format!("Cannot inspect payload directory: {e}"))?;

    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("Payload path must be a real directory".into());
    }

    fs::create_dir_all(output_dir).map_err(|e| format!("Cannot create output directory: {e}"))?;

    let filename = format!("{package_name}-{version}-{operating_system}-{architecture}.tar.gz");

    let archive_path = output_dir.join(&filename);
    let checksum_path = output_dir.join(format!("{filename}.sha256"));
    let temporary_path = output_dir.join(format!(".{filename}.part"));

    if archive_path.exists() || checksum_path.exists() {
        return Err("Package archive or checksum already exists".into());
    }

    let result = create_archive(payload_dir, &temporary_path);

    if let Err(error) = result {
        let _ = fs::remove_file(&temporary_path);
        return Err(error);
    }

    if let Err(error) = fs::rename(&temporary_path, &archive_path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(format!("Cannot finalize package archive: {error}"));
    }

    let result = (|| {
        let sha256 = hash_file(&archive_path)?;
        let size = fs::metadata(&archive_path)
            .map_err(|e| format!("Cannot inspect generated archive: {e}"))?
            .len();

        let checksum = format!("{sha256}  {filename}\n");
        fs::write(&checksum_path, checksum)
            .map_err(|e| format!("Cannot write checksum file: {e}"))?;

        Ok(PackageArchive {
            archive_path: archive_path.clone(),
            checksum_path: checksum_path.clone(),
            sha256,
            size,
        })
    })();

    if result.is_err() {
        let _ = fs::remove_file(&archive_path);
        let _ = fs::remove_file(&checksum_path);
    }

    result
}

fn validate_component(value: &str) -> Result<(), String> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || value == "."
        || value == ".."
    {
        return Err(format!("Invalid archive filename component: {value}"));
    }

    Ok(())
}

fn create_archive(payload_dir: &Path, destination: &Path) -> Result<(), String> {
    let file = File::create(destination).map_err(|e| format!("Cannot create archive: {e}"))?;

    let encoder = GzEncoder::new(file, Compression::default());
    let mut archive = Builder::new(encoder);
    let mut file_count = 0usize;

    append_directory(&mut archive, payload_dir, payload_dir, &mut file_count)?;

    if file_count == 0 {
        return Err("Payload directory contains no regular files".into());
    }

    let encoder = archive
        .into_inner()
        .map_err(|e| format!("Cannot finish tar archive: {e}"))?;

    let file = encoder
        .finish()
        .map_err(|e| format!("Cannot finish gzip archive: {e}"))?;

    file.sync_all()
        .map_err(|e| format!("Cannot sync archive: {e}"))?;

    Ok(())
}

fn append_directory(
    archive: &mut Builder<GzEncoder<File>>,
    root: &Path,
    directory: &Path,
    file_count: &mut usize,
) -> Result<(), String> {
    let mut entries = fs::read_dir(directory)
        .map_err(|e| format!("Cannot read payload directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Cannot list payload files: {e}"))?;

    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;

        let relative = path
            .strip_prefix(root)
            .map_err(|_| "Payload path escaped its root".to_string())?;

        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err("Unsafe path found in package payload".into());
        }

        let file_type = metadata.file_type();

        if file_type.is_symlink() {
            return Err(format!(
                "Symbolic links are not supported in package payloads: {}",
                relative.display()
            ));
        }

        if file_type.is_dir() {
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Directory);
            header.set_size(0);
            header.set_mode(directory_mode(&metadata));
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header.set_cksum();

            archive
                .append_data(&mut header, relative, io::empty())
                .map_err(|e| format!("Cannot archive directory: {e}"))?;

            append_directory(archive, root, &path, file_count)?;
        } else if file_type.is_file() {
            let mut header = Header::new_gnu();
            header.set_entry_type(EntryType::Regular);
            header.set_size(metadata.len());
            header.set_mode(file_mode(&metadata));
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header.set_cksum();

            let mut file =
                File::open(&path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;

            archive
                .append_data(&mut header, relative, &mut file)
                .map_err(|e| format!("Cannot archive {}: {e}", relative.display()))?;

            *file_count += 1;
        } else {
            return Err(format!(
                "Unsupported special file in payload: {}",
                relative.display()
            ));
        }
    }

    Ok(())
}

#[cfg(unix)]
fn file_mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    if metadata.permissions().mode() & 0o111 != 0 {
        0o755
    } else {
        0o644
    }
}

#[cfg(not(unix))]
fn file_mode(_metadata: &fs::Metadata) -> u32 {
    0o644
}

#[cfg(unix)]
fn directory_mode(_metadata: &fs::Metadata) -> u32 {
    0o755
}

#[cfg(not(unix))]
fn directory_mode(_metadata: &fs::Metadata) -> u32 {
    0o755
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("Cannot read generated archive: {e}"))?;

    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("Cannot hash generated archive: {e}"))?;

        if count == 0 {
            break;
        }

        hasher.update(&buffer[..count]);
    }

    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_directory() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();

        let path =
            std::env::temp_dir().join(format!("opm-archive-test-{}-{unique}", std::process::id()));

        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn creates_archive_and_checksum() {
        let root = test_directory();
        let payload = root.join("payload");
        let output = root.join("dist");

        fs::create_dir_all(payload.join("bin")).unwrap();
        fs::write(payload.join("bin/hello"), b"Hello from OPM!\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(payload.join("bin/hello"), fs::Permissions::from_mode(0o755))
                .unwrap();
        }

        let result =
            build_package_archive(&payload, &output, "hello", "1.1.0", "android", "aarch64")
                .unwrap();

        assert!(result.archive_path.exists());
        assert!(result.checksum_path.exists());
        assert_eq!(result.sha256.len(), 64);
        assert!(result.size > 0);

        let checksum = fs::read_to_string(&result.checksum_path).unwrap();
        assert!(checksum.starts_with(&result.sha256));

        let file = File::open(&result.archive_path).unwrap();
        let decoder = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(decoder);

        let entries = archive.entries().unwrap();
        let mut found_hello = false;

        for entry in entries {
            let entry = entry.unwrap();
            let path = entry.path().unwrap().into_owned();

            if path == Path::new("bin/hello") {
                found_hello = true;
                assert_eq!(entry.header().mode().unwrap() & 0o777, 0o755);
            }
        }

        assert!(found_hello);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_empty_payload() {
        let root = test_directory();
        let payload = root.join("payload");
        fs::create_dir_all(&payload).unwrap();

        let result = build_package_archive(
            &payload,
            &root.join("dist"),
            "hello",
            "1.1.0",
            "android",
            "aarch64",
        );

        assert!(result.is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_unsafe_filename_components() {
        assert!(validate_component("../hello").is_err());
        assert!(validate_component("hello/world").is_err());
        assert!(validate_component("hello").is_ok());
    }
}

/// Safely extract a verified package archive into an empty staging directory.
pub fn extract_package_archive(
    archive_path: impl AsRef<std::path::Path>,
    staging_dir: impl AsRef<std::path::Path>,
) -> Result<Vec<crate::receipts::OwnedFile>, String> {
    use flate2::read::GzDecoder;
    use std::collections::HashSet;
    use std::fs::{self, File, OpenOptions};
    use std::path::Component;
    use tar::{Archive, EntryType};

    const MAX_ENTRIES: usize = 10_000;
    const MAX_EXPANDED_SIZE: u64 = 1024 * 1024 * 1024;

    let staging_dir = staging_dir.as_ref();

    let metadata = fs::symlink_metadata(staging_dir)
        .map_err(|e| format!("Cannot inspect staging directory: {e}"))?;

    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("Staging path must be a real directory".into());
    }

    if fs::read_dir(staging_dir)
        .map_err(|e| e.to_string())?
        .next()
        .is_some()
    {
        return Err("Staging directory must be empty".into());
    }

    let archive_file = File::open(archive_path.as_ref())
        .map_err(|e| format!("Cannot open package archive: {e}"))?;

    let decoder = GzDecoder::new(archive_file);
    let mut archive = Archive::new(decoder);

    let mut seen = HashSet::new();
    let mut directories = HashSet::new();
    let mut owned_files = Vec::new();
    let mut total_size = 0u64;

    let result = (|| -> Result<Vec<crate::receipts::OwnedFile>, String> {
        let entries = archive
            .entries()
            .map_err(|e| format!("Cannot read package archive: {e}"))?;

        for (index, entry_result) in entries.enumerate() {
            if index >= MAX_ENTRIES {
                return Err("Package archive contains too many entries".into());
            }

            let mut entry =
                entry_result.map_err(|e| format!("Invalid package archive entry: {e}"))?;

            let raw_path = entry
                .path()
                .map_err(|e| format!("Invalid archive path: {e}"))?
                .into_owned();

            // Allow standard `tar -C dir -czf out.tar.gz .` archives with a leading `./`
            // while still strictly rejecting `..`, absolute paths, prefixes, and interior `.`.
            let path = raw_path
                .strip_prefix(".")
                .unwrap_or(&raw_path)
                .to_path_buf();

            if path.as_os_str().is_empty() {
                if entry.header().entry_type() == EntryType::Directory {
                    continue;
                }
                return Err(format!("Unsafe archive path: {}", raw_path.display()));
            }

            if path
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(format!("Unsafe archive path: {}", raw_path.display()));
            }

            let relative = path
                .to_str()
                .ok_or("Package archive contains a non-UTF-8 path")?
                .to_string();

            if !seen.insert(relative.clone()) {
                return Err(format!("Duplicate archive entry: {relative}"));
            }

            let destination = staging_dir.join(&path);
            let entry_type = entry.header().entry_type();

            if entry_type == EntryType::Directory {
                fs::create_dir_all(&destination)
                    .map_err(|e| format!("Cannot create directory: {e}"))?;

                directories.insert(relative);
                continue;
            }

            if entry_type != EntryType::Regular {
                return Err(format!("Unsupported archive entry type: {relative}"));
            }

            let size = entry
                .header()
                .size()
                .map_err(|e| format!("Invalid file size for {relative}: {e}"))?;

            total_size = total_size
                .checked_add(size)
                .ok_or("Package expanded size overflow")?;

            if total_size > MAX_EXPANDED_SIZE {
                return Err("Package exceeds the 1 GiB expanded-size limit".into());
            }

            let parent = destination.parent().ok_or("Invalid package destination")?;

            let mut current = staging_dir.to_path_buf();

            if let Ok(parent_relative) = parent.strip_prefix(staging_dir) {
                for component in parent_relative.components() {
                    if let Component::Normal(name) = component {
                        current.push(name);

                        fs::create_dir_all(&current)
                            .map_err(|e| format!("Cannot create package directory: {e}"))?;

                        let relative_dir = current
                            .strip_prefix(staging_dir)
                            .map_err(|_| "Package directory escaped staging root")?;

                        if !relative_dir.as_os_str().is_empty() {
                            directories.insert(
                                relative_dir
                                    .to_str()
                                    .ok_or("Invalid package directory name")?
                                    .to_string(),
                            );
                        }
                    }
                }
            }

            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)
                .map_err(|e| format!("Cannot create package file {relative}: {e}"))?;

            let copied = std::io::copy(&mut entry, &mut output)
                .map_err(|e| format!("Cannot extract {relative}: {e}"))?;

            if copied != size {
                return Err(format!("Incomplete package file: {relative}"));
            }

            output
                .sync_all()
                .map_err(|e| format!("Cannot sync package file {relative}: {e}"))?;

            drop(output);

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                let archive_mode = entry.header().mode().unwrap_or(0o644);
                let mode = if archive_mode & 0o111 != 0 {
                    0o755
                } else {
                    0o644
                };

                fs::set_permissions(&destination, fs::Permissions::from_mode(mode))
                    .map_err(|e| format!("Cannot set permissions for {relative}: {e}"))?;
            }

            let sha256 = crate::receipts::sha256_file(&destination)?;

            owned_files.push(crate::receipts::OwnedFile {
                path: relative,
                sha256: Some(sha256),
                file_type: crate::receipts::OwnedFileType::File,
            });
        }

        for directory in directories {
            owned_files.push(crate::receipts::OwnedFile {
                path: directory,
                sha256: None,
                file_type: crate::receipts::OwnedFileType::Directory,
            });
        }

        owned_files.sort_by(|a, b| a.path.cmp(&b.path));

        if owned_files.is_empty() {
            return Err("Package archive contains no files".into());
        }

        Ok(owned_files)
    })();

    if result.is_err() {
        // Remove any partially extracted entries from the staging directory
        // (which was verified empty on entry).
        if let Ok(entries) = fs::read_dir(staging_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && !p.is_symlink() {
                    let _ = fs::remove_dir_all(&p);
                } else {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }

    result
}

#[cfg(test)]
mod extract_tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "opm-extract-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_tar_gz<F>(path: &Path, f: F)
    where
        F: FnOnce(&mut Builder<GzEncoder<File>>),
    {
        let file = File::create(path).unwrap();
        let encoder = GzEncoder::new(file, Compression::default());
        let mut builder = Builder::new(encoder);
        f(&mut builder);
        builder.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn extracts_valid_archive_with_hashes_and_permissions() {
        let root = temp_dir("valid");
        let payload = root.join("payload");
        let dist = root.join("dist");
        let staging = root.join("staging");
        fs::create_dir_all(payload.join("bin")).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(payload.join("bin/tool"), b"#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(payload.join("bin/tool"), fs::Permissions::from_mode(0o755))
                .unwrap();
        }

        let archive =
            build_package_archive(&payload, &dist, "tool", "1.0.0", "android", "aarch64").unwrap();
        let owned = extract_package_archive(&archive.archive_path, &staging).unwrap();
        assert!(
            owned
                .iter()
                .any(|f| f.path == "bin/tool" && f.sha256.is_some())
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(staging.join("bin/tool"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_non_empty_staging_directory() {
        let root = temp_dir("non-empty");
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("existing"), b"data").unwrap();
        let dummy = root.join("dummy.tar.gz");
        write_tar_gz(&dummy, |_| {});

        let err = extract_package_archive(&dummy, &staging).unwrap_err();
        assert!(err.contains("must be empty"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_path_traversal_symlink_and_duplicate_entries() {
        let root = temp_dir("unsafe");
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();

        // Path traversal
        let traversal = root.join("traversal.tar.gz");
        write_tar_gz(&traversal, |b| {
            let mut h = Header::new_gnu();
            let raw = b"../escape";
            h.as_gnu_mut().unwrap().name[..raw.len()].copy_from_slice(raw);
            h.set_entry_type(EntryType::Regular);
            h.set_size(0);
            h.set_mode(0o644);
            h.set_cksum();
            b.get_mut().write_all(h.as_bytes()).unwrap();
        });
        assert!(
            extract_package_archive(&traversal, &staging)
                .unwrap_err()
                .contains("Unsafe archive path")
        );

        // Symlink
        let symlink = root.join("symlink.tar.gz");
        write_tar_gz(&symlink, |b| {
            let mut h = Header::new_gnu();
            h.set_entry_type(EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            h.set_cksum();
            b.append_link(&mut h, "bin/evil", "/bin/sh").unwrap();
        });
        assert!(
            extract_package_archive(&symlink, &staging)
                .unwrap_err()
                .contains("Unsupported archive entry type")
        );

        // Duplicate entry
        let dup = root.join("dup.tar.gz");
        write_tar_gz(&dup, |b| {
            for _ in 0..2 {
                let mut h = Header::new_gnu();
                h.set_entry_type(EntryType::Regular);
                h.set_size(1);
                h.set_mode(0o644);
                h.set_cksum();
                b.append_data(&mut h, "bin/a", &b"x"[..]).unwrap();
            }
        });
        assert!(
            extract_package_archive(&dup, &staging)
                .unwrap_err()
                .contains("Duplicate archive entry")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_empty_corrupt_conflicting_and_cleans_partial_staging() {
        let root = temp_dir("corrupt");
        let staging = root.join("staging");
        fs::create_dir_all(&staging).unwrap();

        // Empty archive
        let empty = root.join("empty.tar.gz");
        write_tar_gz(&empty, |_| {});
        assert!(
            extract_package_archive(&empty, &staging)
                .unwrap_err()
                .contains("no files")
        );

        // Corrupt gzip archive
        let corrupt = root.join("corrupt.tar.gz");
        fs::write(&corrupt, b"not-a-gzip-file").unwrap();
        assert!(extract_package_archive(&corrupt, &staging).is_err());

        // Absolute path
        let abs = root.join("abs.tar.gz");
        write_tar_gz(&abs, |b| {
            let mut h = Header::new_gnu();
            let raw = b"/etc/passwd";
            h.as_gnu_mut().unwrap().name[..raw.len()].copy_from_slice(raw);
            h.set_entry_type(EntryType::Regular);
            h.set_size(0);
            h.set_mode(0o644);
            h.set_cksum();
            b.get_mut().write_all(h.as_bytes()).unwrap();
        });
        assert!(
            extract_package_archive(&abs, &staging)
                .unwrap_err()
                .contains("Unsafe archive path")
        );

        // Conflicting file types (directory followed by regular file with same name)
        let conflict = root.join("conflict.tar.gz");
        write_tar_gz(&conflict, |b| {
            let mut d = Header::new_gnu();
            d.set_entry_type(EntryType::Directory);
            d.set_size(0);
            d.set_mode(0o755);
            d.set_cksum();
            b.append_data(&mut d, "bin/item", io::empty()).unwrap();

            let mut f = Header::new_gnu();
            f.set_entry_type(EntryType::Regular);
            f.set_size(1);
            f.set_mode(0o644);
            f.set_cksum();
            b.append_data(&mut f, "bin/item", &b"x"[..]).unwrap();
        });
        assert!(extract_package_archive(&conflict, &staging).is_err());
        assert_eq!(
            fs::read_dir(&staging).unwrap().count(),
            0,
            "Staging dir must be cleaned after partial extraction failure"
        );

        // Partial extraction failure (valid file followed by symlink) cleans staging
        let partial = root.join("partial.tar.gz");
        write_tar_gz(&partial, |b| {
            let mut f = Header::new_gnu();
            f.set_entry_type(EntryType::Regular);
            f.set_size(4);
            f.set_mode(0o755);
            f.set_cksum();
            b.append_data(&mut f, "bin/good", &b"data"[..]).unwrap();

            let mut s = Header::new_gnu();
            s.set_entry_type(EntryType::Symlink);
            s.set_size(0);
            s.set_mode(0o777);
            s.set_cksum();
            b.append_link(&mut s, "bin/bad", "/bin/sh").unwrap();
        });
        assert!(extract_package_archive(&partial, &staging).is_err());
        assert_eq!(
            fs::read_dir(&staging).unwrap().count(),
            0,
            "Staging dir must be empty after symlink error midway"
        );

        let _ = fs::remove_dir_all(root);
    }
}
