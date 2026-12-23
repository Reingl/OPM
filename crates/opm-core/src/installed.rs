use rusqlite::Connection;
use std::path::Path;

const SCHEMA_VERSION: i64 = 1;

pub struct InstalledDatabase {
    connection: Connection,
}

impl InstalledDatabase {
    /// Open or create an OPM installed-package database.
    pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;

        let database = Self { connection };
        database.initialize()?;

        Ok(database)
    }

    /// Create an in-memory database, useful for tests.
    pub fn in_memory() -> rusqlite::Result<Self> {
        let connection = Connection::open_in_memory()?;

        let database = Self { connection };
        database.initialize()?;

        Ok(database)
    }

    /// Initialize the database schema or reject a newer schema.
    fn initialize(&self) -> rusqlite::Result<()> {
        self.connection.execute_batch("PRAGMA foreign_keys = ON;")?;

        let version: i64 = self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;

        if version > SCHEMA_VERSION {
            return Err(rusqlite::Error::InvalidQuery);
        }

        if version == SCHEMA_VERSION {
            return Ok(());
        }

        self.connection.execute_batch(
            "
            PRAGMA foreign_keys = ON;

            BEGIN IMMEDIATE;

            CREATE TABLE packages (
                name TEXT PRIMARY KEY NOT NULL,
                version TEXT NOT NULL,
                source TEXT NOT NULL,
                source_reference TEXT,
                release_asset TEXT,
                sha256 TEXT,
                explicitly_installed INTEGER NOT NULL DEFAULT 1
                    CHECK (explicitly_installed IN (0, 1)),
                protected INTEGER NOT NULL DEFAULT 0
                    CHECK (protected IN (0, 1)),
                externally_managed INTEGER NOT NULL DEFAULT 0
                    CHECK (externally_managed IN (0, 1)),
                installed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE TABLE package_dependencies (
                owner_package TEXT NOT NULL,
                dependency_name TEXT NOT NULL,
                required_version TEXT NOT NULL,
                kind TEXT NOT NULL
                    CHECK (kind IN ('runtime', 'build', 'optional')),
                PRIMARY KEY (owner_package, dependency_name, kind),
                FOREIGN KEY (owner_package)
                    REFERENCES packages(name)
                    ON DELETE CASCADE
            );

            CREATE TABLE owned_files (
                path TEXT PRIMARY KEY NOT NULL,
                package_name TEXT NOT NULL,
                file_type TEXT NOT NULL DEFAULT 'file'
                    CHECK (file_type IN ('file', 'directory', 'symlink')),
                FOREIGN KEY (package_name)
                    REFERENCES packages(name)
                    ON DELETE CASCADE
            );

            CREATE INDEX idx_dependencies_name
                ON package_dependencies(dependency_name);

            CREATE INDEX idx_owned_files_package
                ON owned_files(package_name);

            PRAGMA user_version = 1;

            COMMIT;
            ",
        )?;

        Ok(())
    }

    /// Return the database schema version.
    pub fn schema_version(&self) -> rusqlite::Result<i64> {
        self.connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
    }

    /// Return the number of registered packages.
    pub fn package_count(&self) -> rusqlite::Result<i64> {
        self.connection
            .query_row("SELECT COUNT(*) FROM packages", [], |row| row.get(0))
    }

    /// Return the number of recorded package-owned files.
    pub fn owned_file_count(&self) -> rusqlite::Result<i64> {
        self.connection
            .query_row("SELECT COUNT(*) FROM owned_files", [], |row| row.get(0))
    }

    /// Return whether foreign key enforcement is active on this connection.
    pub fn foreign_keys_enabled(&self) -> rusqlite::Result<bool> {
        let value: i64 = self
            .connection
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
        Ok(value == 1)
    }

    /// Access the underlying SQLite connection.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_database_schema() {
        let database = InstalledDatabase::in_memory().unwrap();

        assert_eq!(database.schema_version().unwrap(), 1);
        assert_eq!(database.package_count().unwrap(), 0);
        assert_eq!(database.owned_file_count().unwrap(), 0);
    }

    #[test]
    fn creates_all_required_tables() {
        let database = InstalledDatabase::in_memory().unwrap();

        for table in ["packages", "package_dependencies", "owned_files"] {
            let exists: bool = database
                .connection
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM sqlite_master
                        WHERE type = 'table' AND name = ?1
                    )",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();

            assert!(exists, "Missing database table: {table}");
        }
    }

    #[test]
    fn rejects_newer_schema_versions() {
        let connection = Connection::open_in_memory().unwrap();

        connection
            .execute_batch("PRAGMA user_version = 999;")
            .unwrap();

        let database = InstalledDatabase { connection };

        assert!(database.initialize().is_err());
    }

    #[test]
    fn initializes_only_once() {
        let database = InstalledDatabase::in_memory().unwrap();

        database.initialize().unwrap();
        database.initialize().unwrap();

        assert_eq!(database.schema_version().unwrap(), 1);
        assert!(database.foreign_keys_enabled().unwrap());
    }

    #[test]
    fn enforces_foreign_keys_when_reopening_existing_db() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "opm-installed-fk-{}-{unique}.sqlite3",
            std::process::id()
        ));

        {
            let db = InstalledDatabase::open(&path).unwrap();
            assert!(db.foreign_keys_enabled().unwrap());
        }

        let reopened = InstalledDatabase::open(&path).unwrap();
        assert!(reopened.foreign_keys_enabled().unwrap());

        let _ = std::fs::remove_file(path);
    }
}
