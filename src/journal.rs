//! SQLite operation log for a single leased project state directory.

use crate::supervisor::{StateOperation, StateReceipt};
use rusqlite::{params, Connection, TransactionBehavior};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum OperationJournalError {
    #[error("operation {0} was already accepted with different contents")]
    OperationMismatch(Uuid),
    #[error("operation journal {path} requires reopening after an uncertain append")]
    RecoveryRequired { path: PathBuf },
    #[error("failed to read legacy journal {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("operation journal database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("invalid operation journal JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported operation journal schema version {0}")]
    Schema(i64),
    #[error("inconsistent operation journal at revision {0}")]
    Corrupt(u64),
}

type Result<T> = std::result::Result<T, OperationJournalError>;

/// The project writer lease must be held from open until drop. The in-memory
/// index only exposes receipts whose transaction has committed.
#[derive(Debug)]
pub struct OperationJournal {
    path: PathBuf,
    connection: Connection,
    receipts: Vec<StateReceipt>,
    by_id: HashMap<Uuid, usize>,
    recovery_required: bool,
}

impl OperationJournal {
    pub fn open(state_dir: &Path) -> Result<Self> {
        let path = state_dir.join("operations.sqlite3");
        let mut connection = Connection::open(&path)?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match tx.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))? {
            0 => {
                // DDL, import and migration marker commit together, even when
                // the legacy log is empty or absent.
                tx.execute_batch(
                    "CREATE TABLE operations (
                        revision INTEGER PRIMARY KEY CHECK (revision > 0),
                        operation_id TEXT NOT NULL UNIQUE,
                        receipt TEXT NOT NULL
                    );
                    CREATE TABLE journal_head (
                        singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                        revision INTEGER NOT NULL
                    );
                    INSERT INTO journal_head VALUES (1, 0);
                    PRAGMA user_version = 1;",
                )?;
                import_legacy(&tx, &state_dir.join("operations.jsonl"))?;
            }
            1 => {}
            version => return Err(OperationJournalError::Schema(version)),
        }

        let mut receipts = Vec::new();
        let mut by_id = HashMap::new();
        {
            let mut statement = tx.prepare(
                "SELECT revision, operation_id, receipt FROM operations ORDER BY revision",
            )?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let expected = receipts.len() as u64 + 1;
                let receipt: StateReceipt = serde_json::from_str(&row.get::<_, String>(2)?)?;
                let id = receipt.operation.operation_id;
                if row.get::<_, u64>(0)? != expected
                    || receipt.revision != expected
                    || row.get::<_, String>(1)? != id.to_string()
                    || by_id.insert(id, receipts.len()).is_some()
                {
                    return Err(OperationJournalError::Corrupt(expected));
                }
                receipts.push(receipt);
            }
        }
        let head: u64 = tx.query_row(
            "SELECT revision FROM journal_head WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?;
        if head != receipts.len() as u64 {
            return Err(OperationJournalError::Corrupt(head));
        }
        tx.commit()?;
        Ok(Self {
            path,
            connection,
            receipts,
            by_id,
            recovery_required: false,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.receipts.len() as u64
    }

    pub fn receipt(&self, operation_id: &Uuid) -> Option<&StateReceipt> {
        self.by_id
            .get(operation_id)
            .map(|&index| &self.receipts[index])
    }

    pub fn ordered(&self) -> Vec<StateReceipt> {
        self.receipts.clone()
    }

    pub fn receipts_after(&self, revision: u64) -> Vec<StateReceipt> {
        self.receipts[revision.min(self.revision()) as usize..].to_vec()
    }

    pub fn accept(&mut self, operation: StateOperation) -> Result<StateReceipt> {
        if self.recovery_required {
            return Err(OperationJournalError::RecoveryRequired {
                path: self.path.clone(),
            });
        }
        if let Some(receipt) = self.receipt(&operation.operation_id) {
            if receipt.operation != operation {
                return Err(OperationJournalError::OperationMismatch(
                    operation.operation_id,
                ));
            }
            return Ok(receipt.clone());
        }
        let receipt = StateReceipt {
            operation,
            revision: self.revision() + 1,
        };
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert(&tx, &receipt)?;
        self.recovery_required = true;
        tx.commit()?;
        self.recovery_required = false;
        self.by_id
            .insert(receipt.operation.operation_id, self.receipts.len());
        self.receipts.push(receipt.clone());
        Ok(receipt)
    }
}

fn insert(tx: &rusqlite::Transaction<'_>, receipt: &StateReceipt) -> Result<()> {
    if tx.execute(
        "UPDATE journal_head SET revision = ?1 WHERE singleton = 1 AND revision + 1 = ?1",
        [receipt.revision],
    )? != 1
    {
        return Err(OperationJournalError::Corrupt(receipt.revision));
    }
    tx.execute(
        "INSERT INTO operations (revision, operation_id, receipt) VALUES (?1, ?2, ?3)",
        params![
            receipt.revision,
            receipt.operation.operation_id.to_string(),
            serde_json::to_string(receipt)?
        ],
    )?;
    Ok(())
}

fn import_legacy(tx: &rusqlite::Transaction<'_>, path: &Path) -> Result<()> {
    let read_error = |source| OperationJournalError::Read {
        path: path.to_owned(),
        source,
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(read_error(error)),
    };
    for line in BufReader::new(file).lines() {
        let line = line.map_err(read_error)?;
        if !line.trim().is_empty() {
            insert(tx, &serde_json::from_str(&line)?)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn receipt(revision: u64) -> StateReceipt {
        StateReceipt {
            revision,
            operation: StateOperation {
                operation_id: Uuid::from_u128(revision.into()),
                base_revision: revision - 1,
                kind: "example".into(),
                payload: serde_json::json!({"value": revision}),
            },
        }
    }

    #[test]
    fn imports_once_and_replays_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("operations.jsonl");
        let original = format!(
            "\r\n{}\r\n{}",
            serde_json::to_string(&receipt(1)).unwrap(),
            serde_json::to_string(&receipt(2)).unwrap()
        );
        fs::write(&legacy, &original).unwrap();
        let mut journal = OperationJournal::open(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&legacy).unwrap(), original);
        assert_eq!(journal.accept(receipt(3).operation).unwrap(), receipt(3));
        drop(journal);
        fs::write(&legacy, "invalid").unwrap();
        let mut journal = OperationJournal::open(dir.path()).unwrap();
        assert_eq!(journal.receipts_after(1), [receipt(2), receipt(3)]);
        assert_eq!(journal.accept(receipt(2).operation).unwrap(), receipt(2));
        let mut changed = receipt(2).operation;
        changed.kind.push('!');
        assert!(matches!(
            journal.accept(changed),
            Err(OperationJournalError::OperationMismatch(_))
        ));
        assert_eq!(journal.revision(), 3);
    }

    #[test]
    fn corrupt_import_rolls_back_and_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("operations.jsonl");
        let first = serde_json::to_string(&receipt(1)).unwrap();
        let mut duplicate = receipt(2);
        duplicate.operation.operation_id = receipt(1).operation.operation_id;
        for tail in [
            "{".into(),
            serde_json::to_string(&receipt(3)).unwrap(),
            serde_json::to_string(&duplicate).unwrap(),
        ] {
            let input = format!("{first}\n{tail}");
            fs::write(&legacy, &input).unwrap();
            assert!(OperationJournal::open(dir.path()).is_err());
            assert_eq!(fs::read_to_string(&legacy).unwrap(), input);
        }
        fs::write(&legacy, first).unwrap();
        assert_eq!(OperationJournal::open(dir.path()).unwrap().revision(), 1);
    }

    #[test]
    fn rejects_inconsistent_sqlite_receipts_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = OperationJournal::open(dir.path()).unwrap();
        journal.accept(receipt(1).operation).unwrap();
        journal
            .connection
            .execute("UPDATE operations SET revision = 2", [])
            .unwrap();
        drop(journal);
        assert!(OperationJournal::open(dir.path()).is_err());
    }
}
