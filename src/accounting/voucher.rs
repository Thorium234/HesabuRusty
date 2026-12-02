use crate::{
    db::Database,
    models::{new_id, Role, UserContext, VoucherRequest},
    money::to_cents,
    AppError, AppResult,
};
use rusqlite::OptionalExtension;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoucherStatus {
    Pending,
    Approved,
    Rejected,
    Paid,
}

#[derive(Debug, Clone)]
pub struct VoucherRecord {
    pub id: String,
    pub reference: String,
    pub payee: String,
    pub amount_cents: i64,
    pub status: String,
}

impl VoucherStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Paid => "paid",
        }
    }
}

pub struct VoucherService<'a> {
    database: &'a Database,
}

impl<'a> VoucherService<'a> {
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    pub fn request(&self, actor: &UserContext, request: &VoucherRequest) -> AppResult<String> {
        if !matches!(
            actor.role,
            Role::Principal | Role::Bursar | Role::AccountsClerk
        ) {
            return Err(AppError::PermissionDenied(
                "role cannot request vouchers".into(),
            ));
        }
        let requester = actor.id.as_deref().ok_or(AppError::AuthenticationFailed)?;
        let amount_cents = to_cents(request.amount)?;
        if amount_cents <= 0 {
            return Err(AppError::InvalidInput(
                "voucher amount must be greater than zero".into(),
            ));
        }
        validate_text(&request.payee, "payee")?;
        validate_text(&request.description, "description")?;
        validate_text(&request.reference, "reference")?;
        let id = new_id();
        self.database.transaction(|tx| {
            tx.execute(
                "INSERT INTO vouchers(id,reference,payee,description,amount_cents,status,requested_by)
                 VALUES (?1,?2,?3,?4,?5,'pending',?6)",
                rusqlite::params![id, request.reference.trim(), request.payee.trim(), request.description.trim(), amount_cents, requester],
            )?;
            audit(tx, actor, "voucher.requested", &id, None, Some(serde_json::json!({"amount_cents":amount_cents,"status":"pending"})))?;
            Ok(())
        })?;
        Ok(id)
    }

    pub fn list(&self, actor: &UserContext) -> AppResult<Vec<VoucherRecord>> {
        if !matches!(
            actor.role,
            Role::Principal | Role::Bursar | Role::AccountsClerk
        ) {
            return Err(AppError::PermissionDenied(
                "role cannot view vouchers".into(),
            ));
        }
        let connection = self.database.connection()?;
        let mut statement = connection.prepare(
            "SELECT id,reference,payee,amount_cents,status FROM vouchers ORDER BY created_at DESC LIMIT 500",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(VoucherRecord {
                id: row.get(0)?,
                reference: row.get(1)?,
                payee: row.get(2)?,
                amount_cents: row.get(3)?,
                status: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn decide(&self, actor: &UserContext, voucher_id: &str, approve: bool) -> AppResult<()> {
        if !actor.role.can_approve_vouchers() {
            return Err(AppError::PermissionDenied(
                "only a principal can approve or reject vouchers".into(),
            ));
        }
        let approver = actor.id.as_deref().ok_or(AppError::AuthenticationFailed)?;
        self.database.transaction(|tx| {
            let (status, requester): (String, String) = tx
                .query_row(
                    "SELECT status,requested_by FROM vouchers WHERE id=?1",
                    [voucher_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| AppError::InvalidInput("voucher not found".into()))?;
            if status != "pending" {
                return Err(AppError::InvalidInput(
                    "only pending vouchers can be decided".into(),
                ));
            }
            if requester == approver {
                return Err(AppError::PermissionDenied(
                    "the requester cannot approve their own voucher".into(),
                ));
            }
            let new_status = if approve {
                VoucherStatus::Approved
            } else {
                VoucherStatus::Rejected
            };
            tx.execute(
                "UPDATE vouchers SET status=?1,approved_by=?2 WHERE id=?3",
                rusqlite::params![new_status.as_str(), approver, voucher_id],
            )?;
            audit(
                tx,
                actor,
                if approve {
                    "voucher.approved"
                } else {
                    "voucher.rejected"
                },
                voucher_id,
                Some(serde_json::json!({"status":"pending"})),
                Some(serde_json::json!({"status":new_status.as_str()})),
            )?;
            Ok(())
        })
    }

    pub fn mark_paid(
        &self,
        actor: &UserContext,
        voucher_id: &str,
        bank_reference: &str,
    ) -> AppResult<()> {
        if !matches!(actor.role, Role::Principal | Role::Bursar) {
            return Err(AppError::PermissionDenied(
                "role cannot pay vouchers".into(),
            ));
        }
        validate_text(bank_reference, "bank reference")?;
        self.database.transaction(|tx| {
            let (status, amount, description): (String, i64, String) = tx.query_row(
                "SELECT status,amount_cents,description FROM vouchers WHERE id=?1",
                [voucher_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).optional()?.ok_or_else(|| AppError::InvalidInput("voucher not found".into()))?;
            if status != "approved" {
                return Err(AppError::InvalidInput("only approved vouchers can be paid".into()));
            }
            let gl_id = new_id();
            tx.execute(
                "INSERT INTO gl_transactions(id,reference,transaction_type,description,created_by)
                 VALUES (?1,?2,'voucher_payment',?3,?4)",
                rusqlite::params![gl_id, bank_reference.trim(), description, actor.id],
            )?;
            add_line(tx, &gl_id, "VOUCHER_EXPENSE", amount, 0)?;
            add_line(tx, &gl_id, "BANK", 0, amount)?;
            ensure_balanced(tx, &gl_id)?;
            tx.execute("UPDATE vouchers SET status='paid' WHERE id=?1", [voucher_id])?;
            audit(tx, actor, "voucher.paid", voucher_id, Some(serde_json::json!({"status":"approved"})), Some(serde_json::json!({"status":"paid","bank_reference":bank_reference.trim(),"amount_cents":amount})))?;
            Ok(())
        })
    }
}

fn ensure_balanced(tx: &rusqlite::Transaction<'_>, transaction_id: &str) -> AppResult<()> {
    let (debits, credits): (i64, i64) = tx.query_row(
        "SELECT COALESCE(SUM(debit_cents),0),COALESCE(SUM(credit_cents),0)
         FROM gl_lines WHERE transaction_id=?1",
        [transaction_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if debits == 0 || debits != credits {
        return Err(AppError::Configuration(format!(
            "refusing to commit unbalanced ledger transaction {transaction_id}"
        )));
    }
    Ok(())
}

fn validate_text(value: &str, label: &str) -> AppResult<()> {
    if value.trim().is_empty() || value.len() > 200 {
        return Err(AppError::InvalidInput(format!(
            "{label} is required and must be at most 200 characters"
        )));
    }
    Ok(())
}

fn add_line(
    tx: &rusqlite::Transaction<'_>,
    transaction_id: &str,
    account: &str,
    debit: i64,
    credit: i64,
) -> AppResult<()> {
    tx.execute(
        "INSERT INTO gl_lines(id,transaction_id,account_code,debit_cents,credit_cents) VALUES (?1,?2,?3,?4,?5)",
        rusqlite::params![new_id(), transaction_id, account, debit, credit],
    )?;
    Ok(())
}

fn audit(
    tx: &rusqlite::Transaction<'_>,
    actor: &UserContext,
    action: &str,
    id: &str,
    before: Option<serde_json::Value>,
    after: Option<serde_json::Value>,
) -> AppResult<()> {
    tx.execute(
        "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,before_json,after_json)
         VALUES (?1,?2,?3,?4,?5,'voucher',?6,?7,?8)",
        rusqlite::params![new_id(), actor.id, actor.username, actor.role.as_str(), action, id, before.map(|v| v.to_string()), after.map(|v| v.to_string())],
    )?;
    Ok(())
}
