use crate::error::{AppError, AppResult};
use keyring::Entry;
use rand::{rngs::OsRng, RngCore};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

pub struct Database {
    connection: Mutex<Connection>,
}

impl Database {
    pub fn open_default() -> AppResult<Self> {
        let path = std::env::var_os("KIKAI_DATABASE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join("KikaiFinTech")
                    .join("kikaifintech.db")
            });
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let key = load_or_create_database_key()?;
        Self::open_with_key(path, &key)
    }

    pub fn open_with_key(path: impl AsRef<Path>, key: &[u8; 32]) -> AppResult<Self> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(path)?;
        let key_hex = hex::encode(key);
        connection.execute_batch(&format!("PRAGMA key = \"x'{key_hex}'\";"))?;
        connection.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
            row.get::<_, i64>(0)
        })?;
        connection.busy_timeout(std::time::Duration::from_secs(8))?;
        connection.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA secure_delete = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA cipher_memory_security = ON;",
        )?;
        crate::db::schema::migrate(&connection)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub(crate) fn connection(&self) -> AppResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| AppError::Configuration("database lock was poisoned".into()))
    }

    pub(crate) fn transaction<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> AppResult<T>,
    ) -> AppResult<T> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let output = operation(&transaction)?;
        transaction.commit()?;
        Ok(output)
    }

    pub fn seed_2026_fee_structure(&self) -> AppResult<()> {
        let boarding = [
            ("BOARDING", "Boarding", [14000_i64, 6500, 4000]),
            ("EWC", "EWC", [1000, 1000, 500]),
            ("PE", "Personal Emolument", [2000, 1000, 500]),
            ("RMI", "RMI", [1000, 1000, 500]),
            ("ADMIN", "Administration Costs", [1000, 1000, 500]),
            ("LTT", "L.T & T", [1000, 1000, 500]),
            ("ACTIVITY", "Activity", [1000, 1000, 500]),
        ];
        self.transaction(|tx| {
            for (code, name, amounts) in boarding {
                for (term, amount) in amounts.into_iter().enumerate() {
                    tx.execute(
                        "INSERT OR IGNORE INTO fee_voteheads
                         (code,name,boarding_status,academic_year,term,amount_cents)
                         VALUES (?1,?2,'boarding',2026,?3,?4)",
                        rusqlite::params![code, name, term + 1, amount * 100],
                    )?;
                }
            }
            for (code, name, amount) in [
                ("LUNCH", "Lunch (Day Scholars)", 5500_i64),
                ("EWC", "EWC", 1000),
                ("ACTIVITY", "Activity", 1000),
                ("ADMIN", "Administration Costs", 1000),
            ] {
                tx.execute(
                    "INSERT OR IGNORE INTO fee_voteheads
                     (code,name,boarding_status,academic_year,term,amount_cents)
                     VALUES (?1,?2,'day',2026,1,?3)",
                    rusqlite::params![code, name, amount * 100],
                )?;
            }
            Ok(())
        })
    }

    pub fn students_count(&self) -> AppResult<i64> {
        Ok(self
            .connection()?
            .query_row("SELECT count(*) FROM students", [], |r| r.get(0))?)
    }
}

fn load_or_create_database_key() -> AppResult<[u8; 32]> {
    let entry = Entry::new("KikaiFinTech", "sqlcipher-database-key")
        .map_err(|e| AppError::Configuration(format!("OS credential store unavailable: {e}")))?;
    let value = match entry.get_password() {
        Ok(value) => value,
        Err(keyring::Error::NoEntry) => {
            let mut key = [0_u8; 32];
            OsRng.fill_bytes(&mut key);
            let value = hex::encode(key);
            entry.set_password(&value).map_err(|e| {
                AppError::Configuration(format!(
                    "could not store database key in OS credential store: {e}"
                ))
            })?;
            value
        }
        Err(e) => {
            return Err(AppError::Configuration(format!(
                "could not retrieve database key: {e}"
            )))
        }
    };
    let decoded = hex::decode(value)
        .map_err(|_| AppError::Configuration("database key is malformed".into()))?;
    decoded
        .try_into()
        .map_err(|_| AppError::Configuration("database key has an invalid length".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlcipher_database_requires_the_original_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("encrypted.db");
        let key = [11_u8; 32];
        {
            let database = Database::open_with_key(&path, &key).unwrap();
            database
                .connection()
                .unwrap()
                .execute(
                    "INSERT INTO settings(key,value) VALUES ('test.value','preserved')",
                    [],
                )
                .unwrap();
        }
        let reopened = Database::open_with_key(&path, &key).unwrap();
        let value: String = reopened
            .connection()
            .unwrap()
            .query_row(
                "SELECT value FROM settings WHERE key='test.value'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(value, "preserved");
        assert!(Database::open_with_key(&path, &[12_u8; 32]).is_err());
    }
}
