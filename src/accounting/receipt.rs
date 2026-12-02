use crate::{
    config::AppSettings,
    db::Database,
    models::{new_id, PaymentMethod, Receipt, ReceiptRequest, Role, Student, UserContext},
    money::{from_cents, to_cents},
    AppError, AppResult,
};
use chrono::{NaiveDate, Utc};
use rusqlite::OptionalExtension;
use rust_decimal::Decimal;

#[derive(Debug, Clone)]
pub struct Allocation {
    pub votehead_code: String,
    pub votehead_name: String,
    pub amount: Decimal,
}

pub struct ReceiptService<'a> {
    database: &'a Database,
}

impl<'a> ReceiptService<'a> {
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    pub fn charge_current_term(
        &self,
        actor: &UserContext,
        student_id: &str,
        academic_year: i32,
        term: u8,
    ) -> AppResult<usize> {
        if !matches!(
            actor.role,
            Role::Principal | Role::Bursar | Role::AccountsClerk
        ) {
            return Err(AppError::PermissionDenied(
                "role cannot post fee charges".into(),
            ));
        }
        if !(1..=3).contains(&term) {
            return Err(AppError::InvalidInput("term must be 1, 2, or 3".into()));
        }
        self.database
            .transaction(|tx| charge_student(tx, actor, student_id, academic_year, term, false))
    }

    pub fn charge_all_current_term(
        &self,
        actor: &UserContext,
        academic_year: i32,
        term: u8,
    ) -> AppResult<usize> {
        if !matches!(actor.role, Role::Principal | Role::Bursar) {
            return Err(AppError::PermissionDenied(
                "role cannot post school-wide fee charges".into(),
            ));
        }
        if !(1..=3).contains(&term) {
            return Err(AppError::InvalidInput("term must be 1, 2, or 3".into()));
        }
        self.database.transaction(|tx| {
            let schedule_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM fee_voteheads WHERE academic_year=?1 AND term=?2 AND amount_cents>0)",
                rusqlite::params![academic_year, term],
                |row| row.get(0),
            )?;
            if !schedule_exists {
                return Err(AppError::InvalidInput(format!(
                    "no fee structure exists for {academic_year} term {term}"
                )));
            }
            let student_ids = {
                let mut statement = tx.prepare("SELECT id FROM students WHERE active=1 ORDER BY admission_number")?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>, _>>()?
            };
            if student_ids.is_empty() {
                return Err(AppError::InvalidInput("no active students are available to bill".into()));
            }
            let mut total = 0;
            for student_id in student_ids {
                total += charge_student(tx, actor, &student_id, academic_year, term, true)?;
            }
            Ok(total)
        })
    }

    pub fn post(&self, actor: &UserContext, request: &ReceiptRequest) -> AppResult<Receipt> {
        if !actor.role.can_post_receipts() {
            return Err(AppError::PermissionDenied(
                "role cannot post receipts".into(),
            ));
        }
        if request.method == PaymentMethod::Cash && actor.role != Role::Principal {
            return Err(AppError::PermissionDenied(
                "cash is prohibited unless a principal posts the exception".into(),
            ));
        }
        let amount_cents = to_cents(request.amount)?;
        let reference = request.reference.trim();
        if reference.is_empty() || reference.len() > 128 {
            return Err(AppError::InvalidInput(
                "payment reference is required and must be at most 128 characters".into(),
            ));
        }
        let receipt_id = new_id();
        let paid_at = request.paid_at.to_string();
        let actor_name = actor.username.clone();
        let current_profile = AppSettings::load(self.database)?.school;
        let receipt = self.database.transaction(|tx| {
            let student = load_student(tx, &request.student_id)?;
            if !student.active {
                return Err(AppError::InvalidInput("cannot post a receipt for an inactive student".into()));
            }
            let duplicate: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM receipts WHERE reference=?1 COLLATE NOCASE AND status='posted')",
                [reference],
                |row| row.get(0),
            )?;
            if duplicate {
                return Err(AppError::InvalidInput("payment reference has already been posted".into()));
            }
            let receipt_number = next_receipt_number(tx, request.paid_at)?;
            tx.execute(
                "INSERT INTO receipts(id,receipt_number,student_id,reference,paid_at,amount_cents,method,payer_details,posted_by,bank_verified)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                rusqlite::params![
                    receipt_id, receipt_number, request.student_id, reference, paid_at, amount_cents,
                    request.method.as_str(), request.payer_details, actor_name,
                    if request.method == PaymentMethod::Mpesa { 1 } else { 0 }
                ],
            )?;
            let mut balances = load_due_balances(tx, &request.student_id)?;
            let advance_applied = apply_prior_credits(
                tx,
                &request.student_id,
                Some(&receipt_id),
                &mut balances,
                current_profile.academic_year,
                current_profile.term,
                actor,
            )?;
            let (current_allocations, remaining) = allocate_with_cascade(
                tx,
                &request.student_id,
                &mut balances,
                amount_cents,
                current_profile.academic_year,
                current_profile.term,
                actor,
            )?;
            let allocated = amount_cents - remaining;
            for (charge_index, amount) in current_allocations {
                tx.execute(
                    "INSERT INTO receipt_allocations(id,receipt_id,charge_id,amount_cents) VALUES (?1,?2,?3,?4)",
                    rusqlite::params![new_id(), receipt_id, balances[charge_index].id, amount],
                )?;
            }
            let gl_id = new_id();
            let cash_account = match request.method {
                PaymentMethod::BankSlip => "BANK",
                PaymentMethod::Mpesa => "MPESA_CLEARING",
                PaymentMethod::Cash => "CASH",
            };
            tx.execute(
                "INSERT INTO gl_transactions(id,reference,transaction_type,description,created_by)
                 VALUES (?1,?2,'receipt',?3,?4)",
                rusqlite::params![
                    gl_id, receipt_number, format!("Fee payment from {}", student.full_name), actor.id
                ],
            )?;
            add_gl_line(tx, &gl_id, cash_account, amount_cents, 0)?;
            if allocated > 0 {
                add_gl_line(tx, &gl_id, "ACCOUNTS_RECEIVABLE", 0, allocated)?;
            }
            if remaining > 0 {
                add_gl_line(tx, &gl_id, "STUDENT_CREDIT", 0, remaining)?;
            }
            ensure_gl_balanced(tx, &gl_id)?;
            let snapshot = serde_json::json!({
                "receipt_number": receipt_number,
                "admission_number": student.admission_number,
                "reference": reference,
                "amount_cents": amount_cents,
                "method": request.method.as_str(),
                "allocations_cents": allocated,
                "advance_applied_cents": advance_applied,
                "student_credit_cents": remaining
            });
            audit(tx, actor, "receipt.posted", "receipt", &receipt_id, None, Some(snapshot))?;
            Ok(Receipt {
                id: receipt_id.clone(),
                receipt_number,
                student_id: request.student_id.clone(),
                reference: reference.to_owned(),
                paid_at: request.paid_at,
                amount: from_cents(amount_cents),
                method: request.method,
                posted_by: actor.username.clone(),
            })
        })?;
        Ok(receipt)
    }

    pub fn reverse(&self, actor: &UserContext, receipt_id: &str, reason: &str) -> AppResult<()> {
        if actor.role != Role::Principal {
            return Err(AppError::PermissionDenied(
                "only a principal can reverse a posted receipt".into(),
            ));
        }
        if reason.trim().is_empty() || reason.trim().len() > 500 {
            return Err(AppError::InvalidInput(
                "a reversal reason of at most 500 characters is required".into(),
            ));
        }
        self.database.transaction(|tx| {
            let receipt = tx.query_row(
                "SELECT receipt_number,status FROM receipts WHERE id=?1",
                [receipt_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            ).optional()?;
            let (receipt_number, status) = receipt.ok_or_else(|| AppError::InvalidInput("receipt not found".into()))?;
            if status != "posted" {
                return Err(AppError::InvalidInput("receipt is already reversed".into()));
            }
            tx.execute("UPDATE receipts SET status='voided' WHERE id=?1", [receipt_id])?;
            let original_gl = tx.query_row(
                "SELECT id FROM gl_transactions WHERE reference=?1 AND transaction_type='receipt'",
                [&receipt_number],
                |row| row.get::<_, String>(0),
            )?;
            let reversal_id = new_id();
            tx.execute(
                "INSERT INTO gl_transactions(id,reference,transaction_type,description,created_by)
                 VALUES (?1,?2,'reversal',?3,?4)",
                rusqlite::params![reversal_id, format!("REV-{receipt_number}"), reason.trim(), actor.id],
            )?;
            let lines = {
                let mut stmt = tx.prepare("SELECT account_code,debit_cents,credit_cents FROM gl_lines WHERE transaction_id=?1")?;
                let mapped = stmt.query_map([original_gl], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?))
                })?;
                mapped.collect::<Result<Vec<_>, _>>()?
            };
            for (account, debit, credit) in lines {
                add_gl_line(tx, &reversal_id, &account, credit, debit)?;
            }
            ensure_gl_balanced(tx, &reversal_id)?;
            audit(
                tx,
                actor,
                "receipt.reversed",
                "receipt",
                receipt_id,
                Some(serde_json::json!({"status":"posted"})),
                Some(serde_json::json!({"status":"voided","reason":reason.trim()})),
            )?;
            Ok(())
        })
    }

    pub fn balance_for_student(&self, student_id: &str) -> AppResult<Decimal> {
        let connection = self.database.connection()?;
        let cents: i64 = connection.query_row(
            "SELECT COALESCE((SELECT SUM(amount_cents) FROM fee_charges WHERE student_id=?1),0)
                    -COALESCE((SELECT SUM(ra.amount_cents) FROM receipt_allocations ra
                       JOIN receipts r ON r.id=ra.receipt_id WHERE r.student_id=?1 AND r.status='posted'),0)",
            [student_id],
            |row| row.get(0),
        )?;
        Ok(from_cents(cents))
    }

    pub fn mark_bank_verified(&self, actor: &UserContext, receipt_id: &str) -> AppResult<()> {
        if !actor.role.can_reconcile() {
            return Err(AppError::PermissionDenied(
                "role cannot verify bank receipts".into(),
            ));
        }
        self.database.transaction(|tx| {
            let changed = tx.execute(
                "UPDATE receipts SET bank_verified=1 WHERE id=?1 AND status='posted'",
                [receipt_id],
            )?;
            if changed == 0 {
                return Err(AppError::InvalidInput("posted receipt not found".into()));
            }
            audit(
                tx,
                actor,
                "reconciliation.receipt_verified",
                "receipt",
                receipt_id,
                None,
                Some(serde_json::json!({"bank_verified":true})),
            )?;
            Ok(())
        })
    }
}

fn load_student(tx: &rusqlite::Transaction<'_>, id: &str) -> AppResult<Student> {
    let result = tx.query_row(
        "SELECT id,admission_number,full_name,gender,form_class,stream,boarding_status,parent_name,phone,upi,academic_year,active
         FROM students WHERE id=?1",
        [id],
        |r| {
            let boarding: String = r.get(6)?;
            Ok(Student {
                id: r.get(0)?,
                admission_number: r.get(1)?,
                full_name: r.get(2)?,
                gender: r.get(3)?,
                form_class: r.get(4)?,
                stream: r.get(5)?,
                boarding_status: if boarding == "boarding" { crate::models::BoardingStatus::Boarding } else { crate::models::BoardingStatus::Day },
                parent_name: r.get(7)?,
                phone: r.get(8)?,
                upi: r.get(9)?,
                academic_year: r.get(10)?,
                active: r.get::<_, i64>(11)? == 1,
            })
        },
    ).optional()?.ok_or_else(|| AppError::InvalidInput("student not found".into()))?;
    Ok(result)
}

fn charge_student(
    tx: &rusqlite::Transaction<'_>,
    actor: &UserContext,
    student_id: &str,
    academic_year: i32,
    term: u8,
    allow_empty_schedule: bool,
) -> AppResult<usize> {
    let student = load_student(tx, student_id)?;
    if !student.active {
        return Err(AppError::InvalidInput(
            "cannot bill an inactive student".into(),
        ));
    }
    let rows = {
        let mut statement = tx.prepare(
            "SELECT code,name,amount_cents FROM fee_voteheads
             WHERE boarding_status=?1 AND academic_year=?2 AND term=?3 AND amount_cents>0
             ORDER BY code",
        )?;
        let iter = statement.query_map(
            rusqlite::params![student.boarding_status.as_str(), academic_year, term],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?;
        iter.collect::<Result<Vec<_>, _>>()?
    };
    if rows.is_empty() {
        if allow_empty_schedule {
            return Ok(0);
        }
        return Err(AppError::InvalidInput(format!(
            "no fee structure exists for {} in {academic_year} term {term}",
            student.admission_number
        )));
    }
    let gl_tx = new_id();
    let gl_reference = format!("BILL-{}-{academic_year}-T{term}", student.admission_number);
    tx.execute(
        "INSERT INTO gl_transactions(id,reference,transaction_type,description,created_by)
         VALUES (?1,?2,'fee_charge',?3,?4)",
        rusqlite::params![
            gl_tx,
            gl_reference,
            format!("Term {term} fee billing for {}", student.full_name),
            actor.id
        ],
    )?;
    let mut count = 0;
    let mut total = 0_i64;
    for (code, name, amount) in rows {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM fee_charges WHERE student_id=?1 AND votehead_code=?2 AND academic_year=?3 AND term=?4)",
            rusqlite::params![student_id, code, academic_year, term],
            |row| row.get(0),
        )?;
        if exists {
            continue;
        }
        tx.execute(
            "INSERT INTO fee_charges(id,student_id,votehead_code,votehead_name,academic_year,term,amount_cents)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            rusqlite::params![new_id(), student_id, code, name, academic_year, term, amount],
        )?;
        tx.execute(
            "INSERT INTO gl_lines(id,transaction_id,account_code,debit_cents,credit_cents)
             VALUES (?1,?2,'ACCOUNTS_RECEIVABLE',?3,0)",
            rusqlite::params![new_id(), gl_tx, amount],
        )?;
        tx.execute(
            "INSERT INTO gl_lines(id,transaction_id,account_code,debit_cents,credit_cents)
             VALUES (?1,?2,?3,0,?4)",
            rusqlite::params![new_id(), gl_tx, format!("FEE_INCOME:{code}"), amount],
        )?;
        total += amount;
        count += 1;
    }
    if count == 0 {
        tx.execute("DELETE FROM gl_transactions WHERE id=?1", [&gl_tx])?;
    } else {
        let mut balances = load_due_balances(tx, student_id)?;
        apply_prior_credits(
            tx,
            student_id,
            None,
            &mut balances,
            academic_year,
            term,
            actor,
        )?;
        ensure_gl_balanced(tx, &gl_tx)?;
        tx.execute(
            "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
             VALUES (?1,?2,?3,?4,'fees.charged','student',?5,?6)",
            rusqlite::params![
                new_id(), actor.id, actor.username, actor.role.as_str(), student_id,
                serde_json::json!({
                    "year":academic_year,
                    "term":term,
                    "total_cents":total,
                    "count":count,
                    "date":Utc::now().date_naive().to_string()
                }).to_string()
            ],
        )?;
    }
    Ok(count)
}

#[derive(Debug)]
struct ChargeBalance {
    id: String,
    academic_year: i32,
    term: u8,
    balance_cents: i64,
}

fn load_due_balances(
    tx: &rusqlite::Transaction<'_>,
    student_id: &str,
) -> AppResult<Vec<ChargeBalance>> {
    let mut statement = tx.prepare(
        "SELECT fc.id,fc.academic_year,fc.term,
                fc.amount_cents-COALESCE(SUM(CASE WHEN r.status='posted' THEN ra.amount_cents ELSE 0 END),0) AS balance
         FROM fee_charges fc
         LEFT JOIN receipt_allocations ra ON ra.charge_id=fc.id
         LEFT JOIN receipts r ON r.id=ra.receipt_id
         WHERE fc.student_id=?1
         GROUP BY fc.id
         HAVING balance>0
         ORDER BY fc.academic_year,fc.term,fc.votehead_code,fc.id",
    )?;
    let rows = statement.query_map([student_id], |row| {
        Ok(ChargeBalance {
            id: row.get(0)?,
            academic_year: row.get(1)?,
            term: row.get(2)?,
            balance_cents: row.get(3)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

fn apply_prior_credits(
    tx: &rusqlite::Transaction<'_>,
    student_id: &str,
    excluded_receipt: Option<&str>,
    balances: &mut Vec<ChargeBalance>,
    current_year: i32,
    current_term: u8,
    actor: &UserContext,
) -> AppResult<i64> {
    let credits = {
        let mut statement = tx.prepare(
            "SELECT r.id,r.amount_cents-COALESCE(SUM(CASE WHEN r2.status='posted' THEN ra.amount_cents ELSE 0 END),0) AS credit
             FROM receipts r
             LEFT JOIN receipt_allocations ra ON ra.receipt_id=r.id
             LEFT JOIN receipts r2 ON r2.id=ra.receipt_id
             WHERE r.student_id=?1 AND r.status='posted' AND (?2 IS NULL OR r.id<>?2)
             GROUP BY r.id
             HAVING credit>0
             ORDER BY r.paid_at,r.created_at,r.id",
        )?;
        let rows = statement.query_map(rusqlite::params![student_id, excluded_receipt], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut total_applied = 0_i64;
    for (receipt_id, available) in credits {
        let (allocations, _) = allocate_with_cascade(
            tx,
            student_id,
            balances,
            available,
            current_year,
            current_term,
            actor,
        )?;
        for (index, amount) in allocations {
            tx.execute(
                "INSERT INTO receipt_allocations(id,receipt_id,charge_id,amount_cents)
                 VALUES (?1,?2,?3,?4)",
                rusqlite::params![new_id(), receipt_id, balances[index].id, amount],
            )?;
            total_applied += amount;
        }
    }
    if total_applied > 0 {
        let transaction_id = new_id();
        tx.execute(
            "INSERT INTO gl_transactions(id,reference,transaction_type,description,created_by)
             VALUES (?1,?2,'credit_application',?3,?4)",
            rusqlite::params![
                transaction_id,
                format!("ADV-{}", student_id),
                "Apply existing student advance credit to fee charges",
                actor.id
            ],
        )?;
        add_gl_line(tx, &transaction_id, "STUDENT_CREDIT", total_applied, 0)?;
        add_gl_line(tx, &transaction_id, "ACCOUNTS_RECEIVABLE", 0, total_applied)?;
        ensure_gl_balanced(tx, &transaction_id)?;
        tx.execute(
            "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
             VALUES (?1,?2,?3,?4,'advance_credit.applied','student',?5,?6)",
            rusqlite::params![
                new_id(), actor.id, actor.username, actor.role.as_str(), student_id,
                serde_json::json!({"amount_cents":total_applied}).to_string()
            ],
        )?;
    }
    Ok(total_applied)
}

fn allocate_by_priority(
    balances: &mut [ChargeBalance],
    amount: i64,
    current_year: i32,
    current_term: u8,
) -> (Vec<(usize, i64)>, i64) {
    let mut arrears_terms = balances
        .iter()
        .filter(|charge| {
            charge.academic_year < current_year
                || (charge.academic_year == current_year && charge.term < current_term)
        })
        .map(|charge| (charge.academic_year, charge.term))
        .collect::<Vec<_>>();
    arrears_terms.sort_unstable();
    arrears_terms.dedup();
    let current = (0..balances.len())
        .filter(|&i| balances[i].academic_year == current_year && balances[i].term == current_term)
        .collect::<Vec<_>>();
    let mut remaining = amount;
    let mut allocations = Vec::new();
    for (year, term) in arrears_terms {
        let group = (0..balances.len())
            .filter(|&i| balances[i].academic_year == year && balances[i].term == term)
            .collect::<Vec<_>>();
        if remaining <= 0 {
            break;
        }
        let (next, mut rows) = distribute_equally(balances, &group, remaining);
        remaining = next;
        allocations.append(&mut rows);
    }
    if remaining > 0 {
        let (next, mut rows) = distribute_equally(balances, &current, remaining);
        remaining = next;
        allocations.append(&mut rows);
    }
    (allocations, remaining)
}

fn allocate_with_cascade(
    tx: &rusqlite::Transaction<'_>,
    student_id: &str,
    balances: &mut Vec<ChargeBalance>,
    amount: i64,
    current_year: i32,
    current_term: u8,
    actor: &UserContext,
) -> AppResult<(Vec<(usize, i64)>, i64)> {
    let (mut allocations, mut remaining) =
        allocate_by_priority(balances, amount, current_year, current_term);
    for term in (current_term + 1)..=3 {
        if remaining <= 0 {
            break;
        }
        ensure_future_term_charges(tx, student_id, current_year, term, actor)?;
        *balances = load_due_balances(tx, student_id)?;
        let group = (0..balances.len())
            .filter(|&i| balances[i].academic_year == current_year && balances[i].term == term)
            .collect::<Vec<_>>();
        let (next, mut rows) = distribute_equally(balances, &group, remaining);
        remaining = next;
        allocations.append(&mut rows);
    }
    Ok((allocations, remaining))
}

fn ensure_future_term_charges(
    tx: &rusqlite::Transaction<'_>,
    student_id: &str,
    academic_year: i32,
    term: u8,
    actor: &UserContext,
) -> AppResult<()> {
    let student = load_student(tx, student_id)?;
    let rows = {
        let mut statement = tx.prepare(
            "SELECT code,name,amount_cents FROM fee_voteheads
             WHERE boarding_status=?1 AND academic_year=?2 AND term=?3 AND amount_cents>0
             ORDER BY code",
        )?;
        let iter = statement.query_map(
            rusqlite::params![student.boarding_status.as_str(), academic_year, term],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?;
        iter.collect::<Result<Vec<_>, _>>()?
    };
    if rows.is_empty() {
        return Ok(());
    }
    let gl_tx = new_id();
    tx.execute(
        "INSERT INTO gl_transactions(id,reference,transaction_type,description,created_by)
         VALUES (?1,?2,'fee_charge',?3,?4)",
        rusqlite::params![
            gl_tx,
            format!(
                "CASC-BILL-{}-{academic_year}-T{term}",
                student.admission_number
            ),
            format!(
                "Prepayment cascade billing for term {term}: {}",
                student.full_name
            ),
            actor.id
        ],
    )?;
    let mut count = 0;
    let mut total = 0_i64;
    for (code, name, amount) in rows {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM fee_charges WHERE student_id=?1 AND votehead_code=?2 AND academic_year=?3 AND term=?4)",
            rusqlite::params![student_id, code, academic_year, term],
            |row| row.get(0),
        )?;
        if exists {
            continue;
        }
        tx.execute(
            "INSERT INTO fee_charges(id,student_id,votehead_code,votehead_name,academic_year,term,amount_cents)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            rusqlite::params![new_id(), student_id, code, name, academic_year, term, amount],
        )?;
        add_gl_line(tx, &gl_tx, "ACCOUNTS_RECEIVABLE", amount, 0)?;
        add_gl_line(tx, &gl_tx, &format!("FEE_INCOME:{code}"), 0, amount)?;
        total += amount;
        count += 1;
    }
    if count == 0 {
        tx.execute("DELETE FROM gl_transactions WHERE id=?1", [&gl_tx])?;
    } else {
        ensure_gl_balanced(tx, &gl_tx)?;
        tx.execute(
            "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
             VALUES (?1,?2,?3,?4,'fees.cascade_billed','student',?5,?6)",
            rusqlite::params![
                new_id(), actor.id, actor.username, actor.role.as_str(), student_id,
                serde_json::json!({"year":academic_year,"term":term,"total_cents":total,"count":count}).to_string()
            ],
        )?;
    }
    Ok(())
}

fn distribute_equally(
    balances: &mut [ChargeBalance],
    group: &[usize],
    mut remaining: i64,
) -> (i64, Vec<(usize, i64)>) {
    let mut allocations: Vec<(usize, i64)> = Vec::new();
    while remaining > 0 {
        let active = group
            .iter()
            .copied()
            .filter(|&index| balances[index].balance_cents > 0)
            .collect::<Vec<_>>();
        if active.is_empty() {
            break;
        }
        let count = active.len() as i64;
        let equal_share = remaining / count;
        let extra_cents = remaining % count;
        let mut distributed = 0_i64;
        for (position, index) in active.into_iter().enumerate() {
            if remaining == distributed {
                break;
            }
            let share = equal_share
                + if (position as i64) < extra_cents {
                    1
                } else {
                    0
                };
            let amount = share
                .min(balances[index].balance_cents)
                .min(remaining - distributed);
            if amount <= 0 {
                continue;
            }
            balances[index].balance_cents -= amount;
            distributed += amount;
            if let Some(existing) = allocations.iter_mut().find(|row| row.0 == index) {
                existing.1 += amount;
            } else {
                allocations.push((index, amount));
            }
        }
        if distributed == 0 {
            break;
        }
        remaining -= distributed;
    }
    (remaining, allocations)
}

fn next_receipt_number(tx: &rusqlite::Transaction<'_>, date: NaiveDate) -> AppResult<String> {
    let date_key = format!("receipt.sequence.{}", date.format("%Y%m%d"));
    let current: Option<String> = tx
        .query_row(
            "SELECT value FROM settings WHERE key=?1",
            [&date_key],
            |r| r.get(0),
        )
        .optional()?;
    let next = current
        .as_deref()
        .unwrap_or("0")
        .parse::<u32>()
        .map_err(|_| AppError::Configuration("receipt sequence is invalid".into()))?
        .checked_add(1)
        .ok_or_else(|| AppError::Configuration("receipt sequence is exhausted".into()))?;
    tx.execute(
        "INSERT INTO settings(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        rusqlite::params![date_key, next.to_string()],
    )?;
    Ok(format!("KFK-{}-{next:06}", date.format("%Y%m%d")))
}

fn add_gl_line(
    tx: &rusqlite::Transaction<'_>,
    transaction_id: &str,
    account: &str,
    debit: i64,
    credit: i64,
) -> AppResult<()> {
    if debit == 0 && credit == 0 {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO gl_lines(id,transaction_id,account_code,debit_cents,credit_cents)
         VALUES (?1,?2,?3,?4,?5)",
        rusqlite::params![new_id(), transaction_id, account, debit, credit],
    )?;
    Ok(())
}

fn ensure_gl_balanced(tx: &rusqlite::Transaction<'_>, transaction_id: &str) -> AppResult<()> {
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

fn audit(
    tx: &rusqlite::Transaction<'_>,
    actor: &UserContext,
    action: &str,
    entity: &str,
    id: &str,
    before: Option<serde_json::Value>,
    after: Option<serde_json::Value>,
) -> AppResult<()> {
    tx.execute(
        "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,before_json,after_json)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        rusqlite::params![
            new_id(), actor.id, actor.username, actor.role.as_str(), action, entity, id,
            before.map(|v| v.to_string()), after.map(|v| v.to_string())
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use std::collections::BTreeMap;

    fn charge(id: &str, year: i32, term: u8, balance_cents: i64) -> ChargeBalance {
        ChargeBalance {
            id: id.into(),
            academic_year: year,
            term,
            balance_cents,
        }
    }

    #[test]
    fn allocation_clears_arrears_then_splits_current_term_evenly() {
        let mut balances = vec![
            charge("arrears", 2025, 3, 50),
            charge("votehead-a", 2026, 1, 200),
            charge("votehead-b", 2026, 1, 200),
            charge("future", 2026, 2, 100),
        ];
        let (allocations, remaining) = allocate_by_priority(&mut balances, 250, 2026, 1);
        let allocated = allocations.into_iter().collect::<BTreeMap<_, _>>();
        assert_eq!(remaining, 0);
        assert_eq!(allocated[&0], 50);
        assert_eq!(allocated[&1], 100);
        assert_eq!(allocated[&2], 100);
        assert!(!allocated.contains_key(&3));
    }

    #[test]
    fn current_term_allocation_does_not_skip_to_future_terms() {
        let mut balances = vec![
            charge("current", 2026, 1, 100),
            charge("next-term", 2026, 2, 75),
        ];
        let (allocations, remaining) = allocate_by_priority(&mut balances, 200, 2026, 1);
        let allocated = allocations.into_iter().collect::<BTreeMap<_, _>>();
        assert_eq!(allocated[&0], 100);
        assert_eq!(balances[1].balance_cents, 75);
        assert_eq!(remaining, 100);
    }

    #[test]
    fn overflow_cascades_through_future_terms_and_posts_bills() {
        let directory = tempfile::tempdir().unwrap();
        let database =
            Database::open_with_key(directory.path().join("cascade-test.db"), &[7_u8; 32]).unwrap();
        let actor = UserContext {
            id: None,
            username: "principal".into(),
            display_name: "Principal".into(),
            role: Role::Principal,
        };
        let allocations = database.transaction(|tx| {
            tx.execute(
                "INSERT INTO students(id,admission_number,full_name,form_class,boarding_status,academic_year)
                 VALUES ('student-1','A001','Test Student','Form 1','boarding',2026)",
                [],
            )?;
            for term in 1..=3 {
                tx.execute(
                    "INSERT INTO fee_voteheads(code,name,boarding_status,academic_year,term,amount_cents)
                     VALUES (?1,?2,'boarding',2026,?3,?4)",
                    rusqlite::params![format!("TERM-{term}"), format!("Term {term}"), term, 5_000],
                )?;
            }
            tx.execute(
                "INSERT INTO fee_charges(id,student_id,votehead_code,votehead_name,academic_year,term,amount_cents)
                 VALUES ('current-charge','student-1','TERM-1','Term 1',2026,1,5000)",
                [],
            )?;
            let mut balances = load_due_balances(tx, "student-1")?;
            let (rows, remaining) =
                allocate_with_cascade(tx, "student-1", &mut balances, 15_000, 2026, 1, &actor)?;
            assert_eq!(remaining, 0);
            Ok(rows
                .into_iter()
                .map(|(index, amount)| (balances[index].term, amount))
                .collect::<BTreeMap<_, _>>())
        }).unwrap();
        assert_eq!(allocations.get(&1), Some(&5_000));
        assert_eq!(allocations.get(&2), Some(&5_000));
        assert_eq!(allocations.get(&3), Some(&5_000));
        let connection = database.connection().unwrap();
        let term_charges: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM fee_charges WHERE student_id='student-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(term_charges, 3);
    }
}
