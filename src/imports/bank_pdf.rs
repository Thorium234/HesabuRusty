use crate::{
    accounting::ReceiptService,
    db::Database,
    models::{new_id, PaymentMethod, ReceiptRequest, Role, UserContext},
    money::{from_cents, to_cents},
    AppError, AppResult,
};
use chrono::NaiveDate;
use regex::Regex;
use rusqlite::OptionalExtension;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

const MAX_PDF_BYTES: u64 = 25 * 1024 * 1024;
const MAX_EXTRACTED_TEXT: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BankPattern {
    pub name: String,
    pub regex: String,
}

impl BankPattern {
    pub fn generic() -> Self {
        Self {
            name: "Generic labeled transaction".into(),
            regex: r"(?m)Ref(?:erence)?\s*[:#]\s*(?P<reference>[A-Z0-9/-]+).*?Date\s*:\s*(?P<date>\d{1,2}[/-]\d{1,2}[/-]\d{4}).*?Amount\s*:\s*(?:KES?\s*)?(?P<amount>[\d,]+(?:\.\d{1,2})?).*?(?:Adm(?:ission)?\s*(?:No|Number)?\s*:\s*(?P<admission_number>[A-Z0-9/-]+))?.*?(?:Payer\s*:\s*(?P<payer>[^\r\n]+))?".into(),
        }
    }

    pub fn validate(&self) -> AppResult<Regex> {
        if self.name.trim().is_empty() || self.name.len() > 100 || self.regex.len() > 4096 {
            return Err(AppError::InvalidInput(
                "bank pattern name or expression is invalid".into(),
            ));
        }
        let compiled = Regex::new(&self.regex)
            .map_err(|e| AppError::InvalidInput(format!("invalid bank regular expression: {e}")))?;
        for required in ["reference", "date", "amount"] {
            if !compiled
                .capture_names()
                .flatten()
                .any(|name| name == required)
            {
                return Err(AppError::InvalidInput(format!(
                    "bank pattern requires a named '{required}' capture"
                )));
            }
        }
        Ok(compiled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedBankEntry {
    pub reference: String,
    pub date: NaiveDate,
    pub amount: Decimal,
    pub payer_details: Option<String>,
    pub admission_number: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconciliationMatch {
    Exact { receipt_id: String },
    UnpostedCredit { student_id: String },
    ManualReview { reason: String },
}

pub fn parse_bank_pdf(
    path: impl AsRef<Path>,
    pattern: &BankPattern,
) -> AppResult<Vec<ParsedBankEntry>> {
    let metadata = fs::metadata(path.as_ref())?;
    if metadata.len() == 0 || metadata.len() > MAX_PDF_BYTES {
        return Err(AppError::InvalidInput(
            "PDF must be between 1 byte and 25 MiB".into(),
        ));
    }
    let text =
        pdf_extract::extract_text(path.as_ref()).map_err(|e| AppError::Pdf(e.to_string()))?;
    parse_bank_text(&text, pattern)
}

pub fn import_bank_pdf(
    database: &Database,
    actor: &UserContext,
    path: impl AsRef<Path>,
    pattern: &BankPattern,
) -> AppResult<Vec<(String, ReconciliationMatch)>> {
    if !actor.role.can_reconcile() {
        return Err(AppError::PermissionDenied(
            "role cannot import bank statements".into(),
        ));
    }
    let entries = parse_bank_pdf(path.as_ref(), pattern)?;
    if entries.is_empty() {
        return Err(AppError::InvalidInput(
            "no bank transactions matched the configured PDF pattern".into(),
        ));
    }
    let source_name = path
        .as_ref()
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("bank-statement.pdf")
        .to_owned();
    database.transaction(|tx| {
        let import_id = new_id();
        tx.execute(
            "INSERT INTO bank_imports(id,source_name,imported_by) VALUES (?1,?2,?3)",
            rusqlite::params![import_id, source_name, actor.id],
        )?;
        let mut outcomes = Vec::new();
        for entry in &entries {
            let cents = to_cents(entry.amount)?;
            let entry_id = new_id();
            let found_receipt = find_exact_receipt(
                tx,
                &entry.reference,
                cents,
                entry.admission_number.as_deref(),
            )?;
            let status = if let Some(receipt_id) = &found_receipt {
                "matched"
            } else {
                "unmatched"
            };
            tx.execute(
                "INSERT INTO bank_entries(id,import_id,reference,transaction_date,amount_cents,payer_details,admission_number,matched_receipt_id,status)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                rusqlite::params![
                    entry_id, import_id, entry.reference, entry.date.to_string(), cents,
                    entry.payer_details, entry.admission_number, found_receipt, status
                ],
            )?;
            if let Some(receipt_id) = found_receipt {
                tx.execute(
                    "UPDATE receipts SET bank_verified=1 WHERE id=?1 AND status='posted'",
                    [&receipt_id],
                )?;
                outcomes.push((entry_id, ReconciliationMatch::Exact { receipt_id }));
            } else if let Some(admission_number) = &entry.admission_number {
                let student_id: Option<String> = tx.query_row(
                    "SELECT id FROM students WHERE admission_number=?1 COLLATE NOCASE AND active=1",
                    [admission_number],
                    |row| row.get(0),
                ).optional()?;
                if let Some(student_id) = student_id {
                    outcomes.push((entry_id, ReconciliationMatch::UnpostedCredit { student_id }));
                } else {
                    outcomes.push((entry_id, ReconciliationMatch::ManualReview { reason: "admission number was not found".into() }));
                }
            } else {
                outcomes.push((entry_id, ReconciliationMatch::ManualReview { reason: "no unique amount/reference match or admission number".into() }));
            }
        }
        tx.execute(
            "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
             VALUES (?1,?2,?3,?4,'reconciliation.imported','bank_import',?5,?6)",
            rusqlite::params![
                new_id(), actor.id, actor.username, actor.role.as_str(), import_id,
                serde_json::json!({"entries":entries.len(),"pattern":pattern.name}).to_string()
            ],
        )?;
        Ok(outcomes)
    })
}

pub fn reconcile_entry(
    database: &Database,
    actor: &UserContext,
    entry_id: &str,
    auto_receipt: bool,
) -> AppResult<ReconciliationMatch> {
    if !actor.role.can_reconcile() {
        return Err(AppError::PermissionDenied(
            "role cannot reconcile bank entries".into(),
        ));
    }
    let (reference, date, cents, payer, admission_number) = {
        let connection = database.connection()?;
        connection
            .query_row(
                "SELECT reference,transaction_date,amount_cents,payer_details,admission_number
             FROM bank_entries WHERE id=?1 AND matched_receipt_id IS NULL",
                [entry_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    AppError::InvalidInput("unmatched bank entry not found".into())
                }
                other => AppError::Database(other),
            })?
    };
    if let Some(admission_number) = admission_number {
        let student_id: Option<String> =
            {
                let connection = database.connection()?;
                connection.query_row(
                "SELECT id FROM students WHERE admission_number=?1 COLLATE NOCASE AND active=1",
                [&admission_number],
                |r| r.get(0),
            ).optional()?
            };
        if let Some(student_id) = student_id {
            if auto_receipt {
                let paid_at = NaiveDate::parse_from_str(&date, "%Y-%m-%d")
                    .map_err(|_| AppError::Configuration("stored bank date is invalid".into()))?;
                let receipt = ReceiptService::new(database).post(
                    actor,
                    &ReceiptRequest {
                        student_id: student_id.clone(),
                        reference: reference.clone(),
                        paid_at,
                        amount: from_cents(cents),
                        method: PaymentMethod::BankSlip,
                        payer_details: payer.clone(),
                    },
                )?;
                database.transaction(|tx| {
                    tx.execute(
                        "UPDATE bank_entries SET matched_receipt_id=?1,status='posted' WHERE id=?2 AND matched_receipt_id IS NULL",
                        rusqlite::params![receipt.id, entry_id],
                    )?;
                    tx.execute(
                        "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
                         VALUES (?1,?2,?3,?4,'reconciliation.auto_receipt_posted','bank_entry',?5,?6)",
                        rusqlite::params![
                            new_id(), actor.id, actor.username, actor.role.as_str(), entry_id,
                            serde_json::json!({"receipt_id":receipt.id,"reference":reference,"amount_cents":cents}).to_string()
                        ],
                    )?;
                    Ok(())
                })?;
                return Ok(ReconciliationMatch::Exact {
                    receipt_id: receipt.id,
                });
            }
            return Ok(ReconciliationMatch::UnpostedCredit { student_id });
        }
    }
    let reason = "student admission number is missing or unknown".to_owned();
    database.transaction(|tx| {
        tx.execute("UPDATE bank_entries SET status='reviewed' WHERE id=?1", [entry_id])?;
        tx.execute(
            "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
             VALUES (?1,?2,?3,?4,'reconciliation.reviewed','bank_entry',?5,?6)",
            rusqlite::params![
                new_id(), actor.id, actor.username, actor.role.as_str(), entry_id,
                serde_json::json!({"reason":reason}).to_string()
            ],
        )?;
        Ok(())
    })?;
    Ok(ReconciliationMatch::ManualReview { reason })
}

fn parse_bank_text(text: &str, pattern: &BankPattern) -> AppResult<Vec<ParsedBankEntry>> {
    if text.len() > MAX_EXTRACTED_TEXT {
        return Err(AppError::InvalidInput(
            "extracted PDF text exceeds 5 MiB".into(),
        ));
    }
    let regex = pattern.validate()?;
    let mut entries = Vec::new();
    for capture in regex.captures_iter(text) {
        let get = |name| capture.name(name).map(|v| v.as_str().trim());
        let reference = get("reference").unwrap_or_default();
        let date = get("date").and_then(parse_date);
        let amount = get("amount").and_then(parse_amount);
        match (reference, date, amount) {
            ("", _, _) => continue,
            (_, Some(date), Some(amount)) if !amount.is_zero() && !amount.is_sign_negative() => {
                entries.push(ParsedBankEntry {
                    reference: reference.to_owned(),
                    date,
                    amount,
                    payer_details: get("payer").filter(|s| !s.is_empty()).map(str::to_owned),
                    admission_number: get("admission_number")
                        .or_else(|| get("adm_no"))
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                });
            }
            _ => {
                return Err(AppError::InvalidInput(format!(
                    "bank transaction '{}' has invalid date or amount",
                    reference
                )))
            }
        }
    }
    Ok(entries)
}

fn parse_date(value: &str) -> Option<NaiveDate> {
    ["%d/%m/%Y", "%d-%m-%Y", "%Y-%m-%d"]
        .iter()
        .find_map(|format| NaiveDate::parse_from_str(value, format).ok())
}

fn parse_amount(value: &str) -> Option<Decimal> {
    let clean = value
        .trim()
        .replace(',', "")
        .replace("KES", "")
        .replace("KSh", "")
        .trim()
        .to_owned();
    clean.parse::<Decimal>().ok()
}

fn find_exact_receipt(
    tx: &rusqlite::Transaction<'_>,
    reference: &str,
    cents: i64,
    admission_number: Option<&str>,
) -> AppResult<Option<String>> {
    let matches = {
        let mut statement = tx.prepare(
            "SELECT r.id,s.admission_number FROM receipts r
             JOIN students s ON s.id=r.student_id
             WHERE r.reference=?1 COLLATE NOCASE AND r.amount_cents=?2
               AND r.status='posted' AND r.bank_verified=0",
        )?;
        let rows = statement.query_map(rusqlite::params![reference, cents], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let filtered = matches
        .into_iter()
        .filter(|(_, adm)| {
            admission_number
                .map(|input| input.eq_ignore_ascii_case(adm))
                .unwrap_or(true)
        })
        .collect::<Vec<_>>();
    if filtered.len() == 1 {
        Ok(filtered.first().map(|(id, _)| id.clone()))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_regex_extracts_exact_amount_and_student() {
        let pattern = BankPattern {
            name: "test".into(),
            regex: r"(?m)Ref:\s*(?P<reference>\S+)\s+Date:\s*(?P<date>\d{2}/\d{2}/\d{4})\s+Amount:\s*(?P<amount>[\d,]+\.\d{2})\s+Adm:\s*(?P<admission_number>\S+)\s+Payer:\s*(?P<payer>[^\r\n]+)".into(),
        };
        let parsed = parse_bank_text(
            "Ref: TX-001 Date: 01/05/2026 Amount: 1,200.00 Adm: A001 Payer: Parent Name",
            &pattern,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].admission_number.as_deref(), Some("A001"));
        assert_eq!(parsed[0].amount, Decimal::new(120000, 2));
    }

    #[test]
    fn patterns_require_named_fields() {
        let invalid = BankPattern {
            name: "bad".into(),
            regex: ".*".into(),
        };
        assert!(invalid.validate().is_err());
    }
}
