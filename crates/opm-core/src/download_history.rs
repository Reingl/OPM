use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadOutcome {
    Success,
    TransferFailed,
    ChecksumRejected,
}

impl DownloadOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::TransferFailed => "transfer_failed",
            Self::ChecksumRejected => "checksum_rejected",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DownloadRecord {
    pub size_bytes: u64,
    pub elapsed_ms: u64,
    pub speed_bytes_per_sec: f64,
}

pub struct DownloadHistory {
    connection: Connection,
}

impl DownloadHistory {
    pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;

        connection.execute_batch(
            "
            PRAGMA journal_mode = WAL;

            CREATE TABLE IF NOT EXISTS download_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                size_bytes INTEGER NOT NULL,
                elapsed_ms INTEGER NOT NULL,
                speed_bytes_per_sec REAL NOT NULL,
                outcome TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );

            CREATE INDEX IF NOT EXISTS idx_download_history_outcome
            ON download_history(outcome, id DESC);
            ",
        )?;

        Ok(Self { connection })
    }

    pub fn last_successful(&self) -> rusqlite::Result<Option<DownloadRecord>> {
        self.connection
            .query_row(
                "
                SELECT size_bytes, elapsed_ms, speed_bytes_per_sec
                FROM download_history
                WHERE outcome = 'success'
                ORDER BY id DESC
                LIMIT 1
                ",
                [],
                |row| {
                    Ok(DownloadRecord {
                        size_bytes: row.get::<_, i64>(0)? as u64,
                        elapsed_ms: row.get::<_, i64>(1)? as u64,
                        speed_bytes_per_sec: row.get(2)?,
                    })
                },
            )
            .optional()
    }

    pub fn record(
        &self,
        size_bytes: u64,
        elapsed_ms: u64,
        outcome: DownloadOutcome,
    ) -> rusqlite::Result<()> {
        let seconds = (elapsed_ms as f64 / 1000.0).max(0.001);
        let speed = size_bytes as f64 / seconds;

        self.connection.execute(
            "
            INSERT INTO download_history
                (size_bytes, elapsed_ms, speed_bytes_per_sec, outcome)
            VALUES (?1, ?2, ?3, ?4)
            ",
            params![
                size_bytes.min(i64::MAX as u64) as i64,
                elapsed_ms.min(i64::MAX as u64) as i64,
                speed,
                outcome.as_str()
            ],
        )?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_retrieves_successful_download() {
        let history = DownloadHistory::open(":memory:").unwrap();

        history
            .record(1_000_000, 2000, DownloadOutcome::Success)
            .unwrap();

        let previous = history.last_successful().unwrap().unwrap();

        assert_eq!(previous.size_bytes, 1_000_000);
        assert_eq!(previous.elapsed_ms, 2000);
        assert!((previous.speed_bytes_per_sec - 500_000.0).abs() < 1.0);
    }

    #[test]
    fn failed_download_does_not_replace_previous_success() {
        let history = DownloadHistory::open(":memory:").unwrap();

        history
            .record(1_000_000, 2000, DownloadOutcome::Success)
            .unwrap();

        history
            .record(500_000, 5000, DownloadOutcome::ChecksumRejected)
            .unwrap();

        let previous = history.last_successful().unwrap().unwrap();

        assert_eq!(previous.size_bytes, 1_000_000);
        assert_eq!(previous.elapsed_ms, 2000);
    }

    #[test]
    fn no_previous_success_returns_none() {
        let history = DownloadHistory::open(":memory:").unwrap();

        assert!(history.last_successful().unwrap().is_none());
    }
}
