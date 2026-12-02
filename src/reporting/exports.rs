use crate::{db::Database, models::Receipt, money::from_cents, AppError, AppResult};
use printpdf::{BuiltinFont, Mm, PdfDocument};
use rust_xlsxwriter::Workbook;
use std::{fs::File, io::BufWriter, path::Path};

pub fn export_balances_csv(database: &Database, path: impl AsRef<Path>) -> AppResult<usize> {
    let rows = balances(database)?;
    let mut writer = csv::Writer::from_path(path)?;
    writer.write_record([
        "Admission Number",
        "Student",
        "Form",
        "Status",
        "Charges (KSh)",
        "Paid (KSh)",
        "Balance (KSh)",
    ])?;
    for row in &rows {
        writer.write_record([
            row.0.clone(),
            row.1.clone(),
            row.2.clone(),
            row.3.clone(),
            from_cents(row.4).to_string(),
            from_cents(row.5).to_string(),
            from_cents(row.4 - row.5).to_string(),
        ])?;
    }
    writer.flush()?;
    Ok(rows.len())
}

pub fn export_balances_xlsx(database: &Database, path: impl AsRef<Path>) -> AppResult<usize> {
    let rows = balances(database)?;
    let mut workbook = Workbook::new();
    let worksheet = workbook.add_worksheet();
    let headers = [
        "Admission Number",
        "Student",
        "Form",
        "Status",
        "Charges (KSh)",
        "Paid (KSh)",
        "Balance (KSh)",
    ];
    for (column, header) in headers.iter().enumerate() {
        worksheet
            .write_string(0, column as u16, *header)
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
    }
    for (index, row) in rows.iter().enumerate() {
        let excel_row = (index + 1) as u32;
        worksheet
            .write_string(excel_row, 0, &row.0)
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
        worksheet
            .write_string(excel_row, 1, &row.1)
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
        worksheet
            .write_string(excel_row, 2, &row.2)
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
        worksheet
            .write_string(excel_row, 3, &row.3)
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
        worksheet
            .write_string(excel_row, 4, from_cents(row.4).to_string())
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
        worksheet
            .write_string(excel_row, 5, from_cents(row.5).to_string())
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
        worksheet
            .write_string(excel_row, 6, from_cents(row.4 - row.5).to_string())
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
    }
    workbook
        .save(path)
        .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
    Ok(rows.len())
}

pub fn export_student_import_template(path: impl AsRef<Path>) -> AppResult<()> {
    let mut workbook = Workbook::new();
    let worksheet = workbook.add_worksheet();
    let headers = [
        "Admission Number",
        "Full Name",
        "Gender",
        "Form Class",
        "Stream",
        "Boarding Status",
        "Parent Name",
        "Phone",
        "UPI",
        "Academic Year",
    ];
    for (column, header) in headers.iter().enumerate() {
        worksheet
            .write_string(0, column as u16, *header)
            .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
    }
    workbook
        .save(path)
        .map_err(|e| AppError::Spreadsheet(e.to_string()))
}

pub fn generate_receipt_pdf(
    receipt: &Receipt,
    school_name: &str,
    path: impl AsRef<Path>,
) -> AppResult<()> {
    let (document, page, layer) =
        PdfDocument::new("School Fee Receipt", Mm(210.0), Mm(297.0), "Receipt");
    let layer = document.get_page(page).get_layer(layer);
    let regular = document
        .add_builtin_font(BuiltinFont::Helvetica)
        .map_err(|e| AppError::Pdf(e.to_string()))?;
    let bold = document
        .add_builtin_font(BuiltinFont::HelveticaBold)
        .map_err(|e| AppError::Pdf(e.to_string()))?;
    layer.use_text(school_name, 18.0, Mm(20.0), Mm(270.0), &bold);
    layer.use_text("OFFICIAL FEE RECEIPT", 12.0, Mm(20.0), Mm(250.0), &bold);
    layer.use_text(
        format!("Receipt: {}", receipt.receipt_number),
        11.0,
        Mm(20.0),
        Mm(230.0),
        &regular,
    );
    layer.use_text(
        format!("Payment reference: {}", receipt.reference),
        11.0,
        Mm(20.0),
        Mm(215.0),
        &regular,
    );
    layer.use_text(
        format!("Paid on: {}", receipt.paid_at),
        11.0,
        Mm(20.0),
        Mm(200.0),
        &regular,
    );
    layer.use_text(
        format!("Amount: KSh {}", receipt.amount),
        14.0,
        Mm(20.0),
        Mm(180.0),
        &bold,
    );
    layer.use_text(
        format!("Payment method: {:?}", receipt.method),
        11.0,
        Mm(20.0),
        Mm(165.0),
        &regular,
    );
    layer.use_text(
        format!("Posted by: {}", receipt.posted_by),
        11.0,
        Mm(20.0),
        Mm(150.0),
        &regular,
    );
    let file = File::create(path)?;
    document
        .save(&mut BufWriter::new(file))
        .map_err(|e| AppError::Pdf(e.to_string()))?;
    Ok(())
}

fn balances(database: &Database) -> AppResult<Vec<(String, String, String, String, i64, i64)>> {
    let connection = database.connection()?;
    let mut statement = connection.prepare(
        "SELECT s.admission_number,s.full_name,s.form_class,s.boarding_status,
            COALESCE((SELECT SUM(c.amount_cents) FROM fee_charges c WHERE c.student_id=s.id),0) AS charges,
            COALESCE((SELECT SUM(a.amount_cents) FROM receipt_allocations a JOIN receipts r ON r.id=a.receipt_id
                WHERE r.student_id=s.id AND r.status='posted'),0) AS paid
         FROM students s WHERE s.active=1 ORDER BY s.admission_number",
    )?;
    let rows = statement.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}
