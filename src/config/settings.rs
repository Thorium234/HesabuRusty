use crate::{db::Database, models::UserContext, AppError, AppResult};
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use keyring::Entry;
use rand::{rngs::OsRng, RngCore};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchoolProfile {
    pub name: String,
    pub postal_address: String,
    pub ministry_details: String,
    pub bank_name: String,
    pub bank_account: String,
    pub paybill: String,
    pub academic_year: i32,
    pub term: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppSettings {
    pub school: SchoolProfile,
    pub confirmation_sms_enabled: bool,
    pub sms_provider: Option<SmsProviderSettings>,
    pub bank_regex: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmsProviderSettings {
    pub provider: String,
    pub username: String,
    pub sender_id: Option<String>,
    pub api_key: String,
}

impl AppSettings {
    pub fn load(database: &Database) -> AppResult<Self> {
        let connection = database.connection()?;
        let mut settings = Self::default();
        let mut statement = connection.prepare("SELECT key,value FROM settings")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (key, value) = row?;
            match key.as_str() {
                "school.profile" => {
                    settings.school = serde_json::from_str(&value)?;
                }
                "school.name" if settings.school.name.is_empty() => settings.school.name = value,
                "sms.confirmation_enabled" => settings.confirmation_sms_enabled = value == "true",
                "bank.regex" => settings.bank_regex = Some(value),
                _ => {}
            }
        }
        Ok(settings)
    }

    pub fn save_school_profile(
        &self,
        database: &Database,
        actor: &UserContext,
        profile: &SchoolProfile,
    ) -> AppResult<()> {
        if !actor.role.can_manage_users() {
            return Err(AppError::PermissionDenied(
                "only a principal can change the school profile".into(),
            ));
        }
        if profile.name.trim().is_empty()
            || !(2000..=2200).contains(&profile.academic_year)
            || !(1..=3).contains(&profile.term)
        {
            return Err(AppError::InvalidInput(
                "school name, supported academic year, and valid academic term are required".into(),
            ));
        }
        let value = serde_json::to_string(profile)?;
        database.transaction(|tx| {
            let before = tx.query_row(
                "SELECT value FROM settings WHERE key='school.profile'",
                [],
                |row| row.get::<_, String>(0),
            ).optional()?;
            tx.execute(
                "INSERT INTO settings(key,value,updated_by,updated_at)
                 VALUES ('school.profile',?1,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_by=excluded.updated_by,updated_at=excluded.updated_at",
                rusqlite::params![value, actor.id],
            )?;
            audit_setting(tx, actor, "school.profile.changed", "school.profile", before, Some(value.clone()))?;
            Ok(())
        })
    }

    pub fn save_bank_pattern(
        database: &Database,
        actor: &UserContext,
        pattern: &str,
    ) -> AppResult<()> {
        if !actor.role.can_manage_users() {
            return Err(AppError::PermissionDenied(
                "only a principal can change bank extraction patterns".into(),
            ));
        }
        crate::imports::BankPattern {
            name: "Configured bank statement".into(),
            regex: pattern.into(),
        }
        .validate()?;
        database.transaction(|tx| {
            let before: Option<String> = tx.query_row(
                "SELECT value FROM settings WHERE key='bank.regex'",
                [],
                |row| row.get(0),
            ).optional()?;
            tx.execute(
                "INSERT INTO settings(key,value,updated_by,updated_at) VALUES ('bank.regex',?1,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_by=excluded.updated_by,updated_at=excluded.updated_at",
                rusqlite::params![pattern, actor.id],
            )?;
            audit_setting(tx, actor, "bank.pattern.changed", "bank.regex", before, Some(pattern.into()))?;
            Ok(())
        })
    }

    pub fn save_confirmation_sms(
        database: &Database,
        actor: &UserContext,
        enabled: bool,
    ) -> AppResult<()> {
        if !actor.role.can_manage_users() {
            return Err(AppError::PermissionDenied(
                "only a principal can change payment notification settings".into(),
            ));
        }
        database.transaction(|tx| {
            let before: Option<String> = tx.query_row(
                "SELECT value FROM settings WHERE key='sms.confirmation_enabled'",
                [],
                |row| row.get(0),
            ).optional()?;
            let value = enabled.to_string();
            tx.execute(
                "INSERT INTO settings(key,value,updated_by,updated_at) VALUES ('sms.confirmation_enabled',?1,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_by=excluded.updated_by,updated_at=excluded.updated_at",
                rusqlite::params![value, actor.id],
            )?;
            audit_setting(tx, actor, "sms.payment_confirmation.changed", "sms.confirmation_enabled", before, Some(value))?;
            Ok(())
        })
    }
}

impl Default for SchoolProfile {
    fn default() -> Self {
        use chrono::Datelike;
        Self {
            name: String::new(),
            postal_address: String::new(),
            ministry_details: String::new(),
            bank_name: String::new(),
            bank_account: String::new(),
            paybill: String::new(),
            academic_year: chrono::Utc::now().year(),
            term: 1,
        }
    }
}

pub struct SecretSettings<'a> {
    database: &'a Database,
}

impl<'a> SecretSettings<'a> {
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    pub fn save(&self, actor: &UserContext, key: &str, secret: &str) -> AppResult<()> {
        if !actor.role.can_manage_users() {
            return Err(AppError::PermissionDenied(
                "only a principal can change integration credentials".into(),
            ));
        }
        if key.trim().is_empty() || secret.is_empty() || secret.len() > 8192 {
            return Err(AppError::InvalidInput(
                "invalid integration credential".into(),
            ));
        }
        let ciphertext = encrypt_secret(secret.as_bytes())?;
        self.database.transaction(|tx| {
            let before_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
                [key],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT INTO settings(key,value,updated_by,updated_at) VALUES (?1,?2,?3,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_by=excluded.updated_by,updated_at=excluded.updated_at",
                rusqlite::params![key, ciphertext, actor.id],
            )?;
            audit_setting(
                tx,
                actor,
                "integration.credential.changed",
                key,
                Some(if before_exists { "[encrypted]" } else { "[absent]" }.to_owned()),
                Some("[encrypted]".to_owned()),
            )?;
            Ok(())
        })
    }

    pub fn load(&self, key: &str) -> AppResult<Option<String>> {
        let connection = self.database.connection()?;
        let stored: Option<String> = connection
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        stored.map(|value| decrypt_secret(&value)).transpose()
    }
}

fn encryption_key() -> AppResult<[u8; 32]> {
    let entry = Entry::new("KikaiFinTech", "integration-settings-key")
        .map_err(|e| AppError::Configuration(format!("OS credential store unavailable: {e}")))?;
    let stored = match entry.get_password() {
        Ok(value) => value,
        Err(keyring::Error::NoEntry) => {
            let mut raw = [0_u8; 32];
            OsRng.fill_bytes(&mut raw);
            let encoded = hex::encode(raw);
            entry.set_password(&encoded).map_err(|e| {
                AppError::Configuration(format!("could not store settings encryption key: {e}"))
            })?;
            encoded
        }
        Err(e) => {
            return Err(AppError::Configuration(format!(
                "could not retrieve settings encryption key: {e}"
            )))
        }
    };
    let bytes = hex::decode(stored)
        .map_err(|_| AppError::Configuration("settings encryption key is malformed".into()))?;
    bytes
        .try_into()
        .map_err(|_| AppError::Configuration("settings encryption key has invalid length".into()))
}

fn encrypt_secret(plaintext: &[u8]) -> AppResult<String> {
    let cipher = Aes256Gcm::new_from_slice(&encryption_key()?).map_err(|_| AppError::Crypto)?;
    let mut nonce = [0_u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let encrypted = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext)
        .map_err(|_| AppError::Crypto)?;
    Ok(format!(
        "v1:{}:{}",
        hex::encode(nonce),
        hex::encode(encrypted)
    ))
}

fn decrypt_secret(value: &str) -> AppResult<String> {
    let mut parts = value.split(':');
    let version = parts.next();
    let nonce = parts
        .next()
        .and_then(|v| hex::decode(v).ok())
        .ok_or(AppError::Crypto)?;
    let ciphertext = parts
        .next()
        .and_then(|v| hex::decode(v).ok())
        .ok_or(AppError::Crypto)?;
    if version != Some("v1") || nonce.len() != 12 || parts.next().is_some() {
        return Err(AppError::Crypto);
    }
    let cipher = Aes256Gcm::new_from_slice(&encryption_key()?).map_err(|_| AppError::Crypto)?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext.as_ref())
        .map_err(|_| AppError::Crypto)?;
    String::from_utf8(plaintext).map_err(|_| AppError::Crypto)
}

fn audit_setting(
    tx: &rusqlite::Transaction<'_>,
    actor: &UserContext,
    action: &str,
    key: &str,
    before: Option<String>,
    after: Option<String>,
) -> AppResult<()> {
    tx.execute(
        "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,before_json,after_json)
         VALUES (?1,?2,?3,?4,?5,'setting',?6,?7,?8)",
        rusqlite::params![
            crate::models::new_id(), actor.id, actor.username, actor.role.as_str(), action, key,
            before.map(|v| serde_json::json!({"value":v}).to_string()),
            after.map(|v| serde_json::json!({"value":v}).to_string())
        ],
    )?;
    Ok(())
}
