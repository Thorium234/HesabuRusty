use rusqlite::Connection;

use crate::AppResult;

pub(crate) fn migrate(connection: &Connection) -> AppResult<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );

        CREATE TABLE IF NOT EXISTS users (
            id TEXT PRIMARY KEY NOT NULL,
            username TEXT NOT NULL UNIQUE COLLATE NOCASE,
            display_name TEXT NOT NULL,
            role TEXT NOT NULL CHECK(role IN ('principal','bursar','accounts_clerk')),
            password_hash TEXT NOT NULL,
            active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );

        CREATE TABLE IF NOT EXISTS students (
            id TEXT PRIMARY KEY NOT NULL,
            admission_number TEXT NOT NULL UNIQUE COLLATE NOCASE,
            full_name TEXT NOT NULL,
            gender TEXT,
            form_class TEXT NOT NULL,
            stream TEXT,
            boarding_status TEXT NOT NULL CHECK(boarding_status IN ('boarding','day')),
            parent_name TEXT,
            phone TEXT,
            upi TEXT,
            academic_year INTEGER NOT NULL,
            active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1))
        );
        CREATE INDEX IF NOT EXISTS idx_students_name ON students(full_name);
        CREATE INDEX IF NOT EXISTS idx_students_form ON students(form_class,stream);

        CREATE TABLE IF NOT EXISTS fee_voteheads (
            id INTEGER PRIMARY KEY,
            code TEXT NOT NULL,
            name TEXT NOT NULL,
            boarding_status TEXT NOT NULL CHECK(boarding_status IN ('boarding','day')),
            academic_year INTEGER NOT NULL,
            term INTEGER NOT NULL CHECK(term BETWEEN 1 AND 3),
            amount_cents INTEGER NOT NULL CHECK(amount_cents >= 0),
            UNIQUE(code,boarding_status,academic_year,term)
        );

        CREATE TABLE IF NOT EXISTS fee_charges (
            id TEXT PRIMARY KEY NOT NULL,
            student_id TEXT NOT NULL REFERENCES students(id),
            votehead_code TEXT NOT NULL,
            votehead_name TEXT NOT NULL,
            academic_year INTEGER NOT NULL,
            term INTEGER NOT NULL CHECK(term BETWEEN 1 AND 3),
            amount_cents INTEGER NOT NULL CHECK(amount_cents > 0),
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );
        CREATE INDEX IF NOT EXISTS idx_charges_student ON fee_charges(student_id,academic_year,term);
        CREATE UNIQUE INDEX IF NOT EXISTS idx_charges_unique
            ON fee_charges(student_id,votehead_code,academic_year,term);

        CREATE TABLE IF NOT EXISTS receipts (
            id TEXT PRIMARY KEY NOT NULL,
            receipt_number TEXT NOT NULL UNIQUE,
            student_id TEXT NOT NULL REFERENCES students(id),
            reference TEXT NOT NULL UNIQUE COLLATE NOCASE,
            paid_at TEXT NOT NULL,
            amount_cents INTEGER NOT NULL CHECK(amount_cents > 0),
            method TEXT NOT NULL CHECK(method IN ('bank_slip','mpesa','cash')),
            payer_details TEXT,
            posted_by TEXT NOT NULL,
            bank_verified INTEGER NOT NULL DEFAULT 0 CHECK(bank_verified IN (0,1)),
            status TEXT NOT NULL DEFAULT 'posted' CHECK(status IN ('posted','voided')),
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );
        CREATE INDEX IF NOT EXISTS idx_receipts_student ON receipts(student_id,paid_at);

        CREATE TABLE IF NOT EXISTS receipt_allocations (
            id TEXT PRIMARY KEY NOT NULL,
            receipt_id TEXT NOT NULL REFERENCES receipts(id),
            charge_id TEXT NOT NULL REFERENCES fee_charges(id),
            amount_cents INTEGER NOT NULL CHECK(amount_cents > 0),
            UNIQUE(receipt_id,charge_id)
        );

        CREATE TABLE IF NOT EXISTS gl_transactions (
            id TEXT PRIMARY KEY NOT NULL,
            reference TEXT NOT NULL,
            transaction_type TEXT NOT NULL,
            description TEXT NOT NULL,
            created_by TEXT,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );
        CREATE TABLE IF NOT EXISTS gl_lines (
            id TEXT PRIMARY KEY NOT NULL,
            transaction_id TEXT NOT NULL REFERENCES gl_transactions(id),
            account_code TEXT NOT NULL,
            debit_cents INTEGER NOT NULL DEFAULT 0 CHECK(debit_cents >= 0),
            credit_cents INTEGER NOT NULL DEFAULT 0 CHECK(credit_cents >= 0),
            CHECK ((debit_cents > 0 AND credit_cents = 0) OR (credit_cents > 0 AND debit_cents = 0))
        );

        CREATE TABLE IF NOT EXISTS vouchers (
            id TEXT PRIMARY KEY NOT NULL,
            reference TEXT NOT NULL UNIQUE,
            payee TEXT NOT NULL,
            description TEXT NOT NULL,
            amount_cents INTEGER NOT NULL CHECK(amount_cents > 0),
            status TEXT NOT NULL CHECK(status IN ('pending','approved','rejected','paid')),
            requested_by TEXT NOT NULL REFERENCES users(id),
            approved_by TEXT REFERENCES users(id),
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );

        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL,
            updated_by TEXT,
            updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );

        CREATE TABLE IF NOT EXISTS sms_outbox (
            id TEXT PRIMARY KEY NOT NULL,
            recipient TEXT NOT NULL,
            message TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('queued','sent','failed')),
            provider_reference TEXT,
            error_message TEXT,
            attempts INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
            updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );

        CREATE TABLE IF NOT EXISTS bank_imports (
            id TEXT PRIMARY KEY NOT NULL,
            source_name TEXT NOT NULL,
            imported_by TEXT,
            imported_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );
        CREATE TABLE IF NOT EXISTS bank_entries (
            id TEXT PRIMARY KEY NOT NULL,
            import_id TEXT NOT NULL REFERENCES bank_imports(id),
            reference TEXT NOT NULL,
            transaction_date TEXT NOT NULL,
            amount_cents INTEGER NOT NULL CHECK(amount_cents > 0),
            payer_details TEXT,
            admission_number TEXT,
            matched_receipt_id TEXT REFERENCES receipts(id),
            status TEXT NOT NULL CHECK(status IN ('unmatched','matched','reviewed','posted')),
            UNIQUE(import_id,reference,amount_cents)
        );

        CREATE TABLE IF NOT EXISTS audit_logs (
            id TEXT PRIMARY KEY NOT NULL,
            user_id TEXT,
            username TEXT NOT NULL,
            role TEXT NOT NULL,
            action TEXT NOT NULL,
            entity_type TEXT NOT NULL,
            entity_id TEXT NOT NULL,
            before_json TEXT,
            after_json TEXT,
            occurred_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        );
        CREATE TRIGGER IF NOT EXISTS audit_logs_no_update
        BEFORE UPDATE ON audit_logs BEGIN
            SELECT RAISE(ABORT,'audit logs are immutable');
        END;
        CREATE TRIGGER IF NOT EXISTS audit_logs_no_delete
        BEFORE DELETE ON audit_logs BEGIN
            SELECT RAISE(ABORT,'audit logs are immutable');
        END;

        INSERT OR IGNORE INTO schema_migrations(version) VALUES (1);"
    )?;
    Ok(())
}
