use crate::audit::DetailedRelease;
use crate::providers::github::{GitHubReleaseProvider, download_release_asset_with_stage};
use crate::self_update::{find_checksum_asset, parse_checksum_file};
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn state_dir(root: &Path) -> PathBuf {
    root.join(".opm-state")
}

fn open_database(root: &Path) -> Result<Connection, String> {
    fs::create_dir_all(root).map_err(|e| format!("Cannot create install root: {e}"))?;
    if fs::symlink_metadata(root)
        .map_err(|e| e.to_string())?
        .file_type()
        .is_symlink()
    {
        return Err("Install root cannot be a symbolic link".into());
    }

    let state = state_dir(root);
    fs::create_dir_all(&state).map_err(|e| format!("Cannot create OPM state directory: {e}"))?;

    let db = Connection::open(state.join("installed.sqlite3"))
        .map_err(|e| format!("Cannot open installed-package database: {e}"))?;

    db.execute_batch(
        "
        PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS packages (
            name TEXT PRIMARY KEY NOT NULL,
            version TEXT NOT NULL,
            source TEXT NOT NULL,
            source_reference TEXT,
            release_asset TEXT,
            sha256 TEXT,
            explicitly_installed INTEGER NOT NULL DEFAULT 1,
            protected INTEGER NOT NULL DEFAULT 0,
            externally_managed INTEGER NOT NULL DEFAULT 0,
            installed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS package_dependencies (
            owner_package TEXT NOT NULL,
            dependency_name TEXT NOT NULL,
            required_version TEXT NOT NULL,
            kind TEXT NOT NULL,
            PRIMARY KEY (owner_package, dependency_name, kind),
            FOREIGN KEY (owner_package) REFERENCES packages(name) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS owned_files (
            path TEXT PRIMARY KEY NOT NULL,
            package_name TEXT NOT NULL,
            file_type TEXT NOT NULL DEFAULT 'file',
            FOREIGN KEY (package_name) REFERENCES packages(name) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_owned_files_package
            ON owned_files(package_name);
        ",
    )
    .map_err(|e| format!("Cannot initialize package database: {e}"))?;

    Ok(db)
}

fn safe_relative_path(value: &str) -> Result<PathBuf, String> {
    let path = Path::new(value);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        || value.starts_with(".opm-state/")
        || value == ".opm-state"
    {
        return Err(format!("Unsafe package path: {value}"));
    }
    Ok(path.to_path_buf())
}

fn release_asset<'a>(
    release: &'a DetailedRelease,
    name: &str,
) -> Result<&'a crate::audit::UpstreamReleaseAsset, String> {
    let mut matches = release.assets.iter().filter(|asset| asset.name == name);
    let asset = matches
        .next()
        .ok_or_else(|| format!("Release is missing asset: {name}"))?;
    if matches.next().is_some() {
        return Err(format!("Release contains duplicate asset: {name}"));
    }
    Ok(asset)
}

pub fn install_github(repository: &str, root: &Path) -> Result<(), String> {
    let mut parts = repository.split('/');
    let owner = parts.next().unwrap_or_default();
    let repo = parts.next().unwrap_or_default();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return Err("Repository must be OWNER/REPOSITORY".into());
    }

    let root = root.to_path_buf();
    if root == Path::new("/") || root == Path::new("/data/data/com.termux/files/usr") {
        return Err("Refusing to use a system or Termux prefix as the install root".into());
    }

    let db = open_database(&root)?;
    let provider = GitHubReleaseProvider::new()?;
    let release = provider
        .fetch_latest_detailed(owner, repo)?
        .ok_or_else(|| "Repository has no published GitHub release".to_string())?;

    let manifest_asset = release_asset(&release, "opm.toml")?;
    let manifest_text = provider.fetch_text_asset(&manifest_asset.download_url, 256 * 1024)?;
    let manifest = crate::parse_manifest(&manifest_text)
        .map_err(|e| format!("Invalid package manifest: {e}"))?;
    manifest.validate()?;

    if !manifest.supports_host() {
        return Err(format!(
            "Package {} {} does not support this platform ({}-{})",
            manifest.package.name,
            manifest.package.version,
            crate::host_os(),
            crate::host_architecture()
        ));
    }

    if manifest.dependencies.len() != 0 {
        return Err("This OPM version does not yet resolve package dependencies; refusing to install an incomplete package".into());
    }

    let name = &manifest.package.name;
    let version = &manifest.package.version;

    let already_installed: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM packages WHERE name = ?1)",
            [name],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if already_installed {
        return Err(format!(
            "{name} is already installed. Package upgrades are not enabled yet."
        ));
    }

    let archive_name = format!(
        "{name}-{version}-{}-{}.tar.gz",
        crate::host_os(),
        crate::host_architecture()
    );
    let archive = release_asset(&release, &archive_name)?;
    let checksum_asset = find_checksum_asset(&release.assets, &archive_name)?
        .ok_or_else(|| format!("Release is missing the checksum asset for {archive_name}"))?;

    let checksum_text = provider.fetch_text_asset(&checksum_asset.download_url, 64 * 1024)?;
    let expected_sha256 = parse_checksum_file(&checksum_text, &archive_name)?;

    let state = state_dir(&root);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let work = state.join(format!("install-{}-{nonce}", std::process::id()));
    let staging = work.join("staging");
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let archive_path = work.join(&archive_name);
    let download_result = download_release_asset_with_stage(
        &archive.download_url,
        &archive_path,
        &expected_sha256,
        |_, _| {},
        |_| {},
    );

    if let Err(error) = download_result {
        let _ = fs::remove_dir_all(&work);
        return Err(format!("Verified package download failed: {error}"));
    }

    let extracted = match crate::package_archive::extract_package_archive(&archive_path, &staging) {
        Ok(files) => files,
        Err(error) => {
            let _ = fs::remove_dir_all(&work);
            return Err(format!("Package extraction failed: {error}"));
        }
    };

    let files: Vec<_> = extracted
        .into_iter()
        .filter(|entry| matches!(entry.file_type, crate::receipts::OwnedFileType::File))
        .collect();

    if files.is_empty() {
        let _ = fs::remove_dir_all(&work);
        return Err("Package archive contains no installable files".into());
    }

    let mut planned = Vec::new();
    for entry in files {
        let relative = match safe_relative_path(&entry.path) {
            Ok(path) => path,
            Err(error) => {
                let _ = fs::remove_dir_all(&work);
                return Err(error);
            }
        };
        let source = staging.join(&relative);
        let destination = root.join(&relative);

        if destination.exists() || fs::symlink_metadata(&destination).is_ok() {
            let _ = fs::remove_dir_all(&work);
            return Err(format!(
                "Installation conflict: {} already exists",
                relative.display()
            ));
        }

        planned.push((relative, source, destination));
    }

    let mut moved = Vec::new();
    for (relative, source, destination) in &planned {
        if let Some(parent) = destination.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                for path in moved.iter().rev() {
                    let _ = fs::remove_file(path);
                }
                let _ = fs::remove_dir_all(&work);
                return Err(format!("Cannot create package directory: {error}"));
            }
        }

        if let Err(error) = fs::rename(source, destination) {
            for path in moved.iter().rev() {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_dir_all(&work);
            return Err(format!("Cannot install {}: {error}", relative.display()));
        }
        moved.push(destination.clone());
    }

    let transaction = db.unchecked_transaction().map_err(|e| e.to_string())?;
    let database_result = (|| -> Result<(), String> {
        transaction
            .execute(
                "INSERT INTO packages (name, version, source, source_reference, release_asset, sha256)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![name, version, "github", repository, archive_name, expected_sha256],
            )
            .map_err(|e| e.to_string())?;

        for (relative, _, _) in &planned {
            transaction
                .execute(
                    "INSERT INTO owned_files (path, package_name, file_type)
                     VALUES (?1, ?2, 'file')",
                    params![relative.to_string_lossy(), name],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })();

    if let Err(error) = database_result {
        drop(transaction);
        for path in moved.iter().rev() {
            let _ = fs::remove_file(path);
        }
        let _ = fs::remove_dir_all(&work);
        return Err(format!(
            "Could not record installation; files rolled back: {error}"
        ));
    }

    transaction.commit().map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(&work);

    println!("Installed {name} {version}");
    println!("Source: github.com/{repository}");
    println!("Files installed: {}", planned.len());
    println!("Install root: {}", root.display());
    Ok(())
}

pub fn list_installed(root: &Path) -> Result<(), String> {
    let db = open_database(root)?;
    let mut statement = db
        .prepare("SELECT name, version, source_reference FROM packages ORDER BY name")
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;

    let mut count = 0usize;
    for row in rows {
        let (name, version, source) = row.map_err(|e| e.to_string())?;
        println!(
            "{name} {version}  [{}]",
            source.unwrap_or_else(|| "local".into())
        );
        count += 1;
    }

    if count == 0 {
        println!("No packages installed.");
    } else {
        println!("{count} package(s) installed.");
    }
    Ok(())
}

pub fn remove_package(name: &str, root: &Path) -> Result<(), String> {
    let db = open_database(root)?;
    let mut statement = db
        .prepare("SELECT path FROM owned_files WHERE package_name = ?1 ORDER BY length(path) DESC")
        .map_err(|e| e.to_string())?;
    let paths = statement
        .query_map([name], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(statement);

    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM packages WHERE name = ?1)",
            [name],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    if !exists {
        return Err(format!("Package is not installed: {name}"));
    }

    for value in &paths {
        let relative = safe_relative_path(value)?;
        let target = root.join(relative);
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.file_type().is_file() => {
                fs::remove_file(&target)
                    .map_err(|e| format!("Cannot remove {}: {e}", target.display()))?;
            }
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "Refusing to follow unexpected symlink: {}",
                    target.display()
                ));
            }
            Ok(_) => {
                return Err(format!(
                    "Refusing to remove unexpected non-file: {}",
                    target.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }

    db.execute("DELETE FROM packages WHERE name = ?1", [name])
        .map_err(|e| e.to_string())?;

    // Remove only empty parent directories; unrelated files are left untouched.
    for value in paths {
        let mut parent = root.join(safe_relative_path(&value)?);
        parent.pop();
        while parent != root && parent.starts_with(root) {
            match fs::remove_dir(&parent) {
                Ok(()) => {}
                Err(_) => break,
            }
            if !parent.pop() {
                break;
            }
        }
    }

    println!("Removed {name}.");
    Ok(())
}
