//! A repository that keeps an EMP's copy of the EVSE world in a file.

use std::fs::File;
use std::io::{BufReader, BufWriter, ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::repository::{Applied, Change, EvseRepository, InMemoryEvseRepository, SyncState};
use crate::emp::PullEvseDataRecord;
use crate::types::EvseId;

/// Why a file-backed repository could not do what was asked.
#[derive(Debug, thiserror::Error)]
pub enum FileRepositoryError {
    /// The file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: std::io::Error,
    },
    /// The file's contents are not a snapshot this crate wrote.
    #[error("{path} is not an oicp-kit snapshot: {source}")]
    Malformed {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: serde_json::Error,
    },
    /// The snapshot was written in another format. Delete it and pull again.
    #[error("{path} is a snapshot of format {found}, not {SNAPSHOT_VERSION}; delete it and pull again")]
    Version {
        /// The file.
        path: PathBuf,
        /// The format it says it has.
        found: u32,
    },
}

const SNAPSHOT_VERSION: u32 = 2;

#[derive(Deserialize)]
struct Header {
    version: u32,
}

#[derive(Deserialize)]
struct Snapshot {
    state: SyncState,
    records: Vec<PullEvseDataRecord>,
}

#[derive(Serialize)]
struct SnapshotRef<'a> {
    version: u32,
    state: &'a SyncState,
    records: Vec<&'a PullEvseDataRecord>,
}

/// An [`EvseRepository`] backed by a JSON file: held in memory, written when a pull completes.
///
/// For the CLI, a small EMP, or a copy to inspect with `jq`. The file is only ever replaced by a
/// complete one that has reached the disk, so an interrupted pull or a crash leaves the previous
/// snapshot. For a large fleet, implement [`EvseRepository`] over a database.
#[derive(Debug, Clone)]
pub struct FileEvseRepository {
    path: PathBuf,
    copy: InMemoryEvseRepository,
}

impl FileEvseRepository {
    /// Opens the snapshot at `path`, or starts empty when there is none.
    ///
    /// # Errors
    ///
    /// [`FileRepositoryError`] when the file exists but cannot be read, or is not a snapshot this
    /// version wrote. An unreadable file is never treated as an empty copy.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, FileRepositoryError> {
        let path = path.into();
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Self { path, copy: InMemoryEvseRepository::new() });
            }
            Err(source) => return Err(FileRepositoryError::Io { path, source }),
        };
        let malformed = |source| FileRepositoryError::Malformed { path: path.clone(), source };
        let header: Header = serde_json::from_slice(&bytes).map_err(malformed)?;
        if header.version != SNAPSHOT_VERSION {
            return Err(FileRepositoryError::Version { path, found: header.version });
        }
        let snapshot: Snapshot =
            serde_json::from_reader(BufReader::new(bytes.as_slice())).map_err(malformed)?;
        let mut copy = InMemoryEvseRepository::new();
        copy.change(snapshot.records.into_iter().map(|r| Change::Upsert(Box::new(r))).collect());
        copy.state = Some(snapshot.state);
        Ok(Self { path, copy })
    }

    /// The file this repository is backed by.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The copy, for reading.
    #[must_use]
    pub const fn records(&self) -> &InMemoryEvseRepository {
        &self.copy
    }

    /// Writes beside the target, waits for the disk, then renames over it.
    fn write(&self, state: &SyncState) -> std::io::Result<()> {
        let directory = match self.path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        std::fs::create_dir_all(directory)?;
        let mut name = self.path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{}.tmp", std::process::id()));
        let temporary = directory.join(name);

        let written = (|| {
            let mut file = BufWriter::new(File::create(&temporary)?);
            let records = self.copy.iter().collect();
            serde_json::to_writer(&mut file, &SnapshotRef { version: SNAPSHOT_VERSION, state, records })?;
            file.flush()?;
            file.get_ref().sync_all()?;
            std::fs::rename(&temporary, &self.path)
        })();
        if written.is_err() {
            std::fs::remove_file(&temporary).ok();
            return written;
        }
        // The rename itself is only durable once the directory is. Windows cannot open one.
        #[cfg(unix)]
        File::open(directory)?.sync_all()?;
        Ok(())
    }
}

impl EvseRepository for FileEvseRepository {
    type Error = FileRepositoryError;

    async fn state(&self) -> Result<Option<SyncState>, FileRepositoryError> {
        Ok(self.copy.state.clone())
    }

    async fn set_state(&mut self, state: SyncState) -> Result<(), FileRepositoryError> {
        self.write(&state).map_err(|source| FileRepositoryError::Io { path: self.path.clone(), source })?;
        self.copy.state = Some(state);
        Ok(())
    }

    async fn is_empty(&self) -> Result<bool, FileRepositoryError> {
        Ok(self.copy.is_empty())
    }

    async fn evse_ids(&self) -> Result<Vec<EvseId>, FileRepositoryError> {
        Ok(self.copy.records.keys().cloned().collect())
    }

    async fn apply(&mut self, changes: Vec<Change>) -> Result<Applied, FileRepositoryError> {
        Ok(self.copy.change(changes))
    }
}

// Fixtures come from `testkit::samples`, so these tests compile when that feature is on.
#[cfg(all(test, feature = "testkit"))]
mod tests {
    use super::*;
    use crate::testkit::samples;

    fn temporary(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!("oicp-kit-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&directory).ok();
        std::fs::create_dir_all(&directory).unwrap();
        directory.join("snapshot.json")
    }

    fn state() -> SyncState {
        SyncState { watermark: samples::fixed_time(), baseline: samples::fixed_time() }
    }

    #[tokio::test]
    async fn a_snapshot_survives_being_closed_and_opened() {
        let path = temporary("roundtrip");
        let mut repository = FileEvseRepository::open(&path).expect("a missing file starts empty");
        assert_eq!(repository.state().await.unwrap(), None);

        let record = samples::pull_evse_data_record("DE*ABC*E1");
        repository.apply(vec![Change::Upsert(Box::new(record.clone()))]).await.unwrap();
        assert!(!path.exists(), "nothing is written before the pull completes");
        repository.set_state(state()).await.unwrap();

        let reopened = FileEvseRepository::open(&path).unwrap();
        assert_eq!(reopened.state().await.unwrap(), Some(state()));
        assert_eq!(reopened.records().iter().collect::<Vec<_>>(), [&record]);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1,
            "no temporary file is left"
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_not_an_empty_copy() {
        let path = temporary("unreadable");
        // A directory exists and is not readable as a file, for every user and on every platform.
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(FileEvseRepository::open(&path), Err(FileRepositoryError::Io { .. })));
    }

    #[test]
    fn a_foreign_or_older_file_is_refused() {
        let path = temporary("foreign");
        std::fs::write(&path, r#"{"version":1,"records":{}}"#).unwrap();
        assert!(matches!(
            FileEvseRepository::open(&path),
            Err(FileRepositoryError::Version { found: 1, .. })
        ));
        std::fs::write(&path, r#"{"version":2,"rec"#).unwrap();
        assert!(matches!(FileEvseRepository::open(&path), Err(FileRepositoryError::Malformed { .. })));
    }

    #[tokio::test]
    async fn a_failed_write_keeps_the_previous_snapshot_and_state() {
        let path = temporary("failed");
        let mut repository = FileEvseRepository::open(&path).unwrap();
        repository.set_state(state()).await.unwrap();
        let before = std::fs::read(&path).unwrap();

        // Renaming over a non-empty directory fails after the temporary file was written.
        let blocked = path.with_file_name("blocked");
        std::fs::create_dir_all(blocked.join("inside")).unwrap();
        let mut broken = FileEvseRepository { path: blocked, copy: InMemoryEvseRepository::new() };
        assert!(broken.set_state(state()).await.is_err());
        assert_eq!(broken.state().await.unwrap(), None);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            2,
            "no temporary file is left"
        );
    }
}
