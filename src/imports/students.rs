use crate::{
    db::Database,
    models::{new_id, BoardingStatus, NewStudent, Role, UserContext},
    AppError, AppResult,
};
use calamine::{open_workbook_auto, Data, Reader};
use csv::StringRecord;
use std::{collections::HashSet, io::Read, path::Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportIssue {
    pub row: usize,
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct StudentImport {
    pub students: Vec<NewStudent>,
    pub issues: Vec<ImportIssue>,
}

pub fn import_students_csv<R: Read>(input: R) -> AppResult<StudentImport> {
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(input);
    let headers = reader.headers()?.clone();
    parse_rows(
        headers,
        reader.records().enumerate().map(|(i, row)| {
            row.map(|record| (i + 2, record))
                .map_err(|e| AppError::InvalidInput(format!("CSV row {}: {e}", i + 2)))
        }),
    )
}

pub fn import_students_xlsx(path: impl AsRef<Path>) -> AppResult<StudentImport> {
    let mut workbook =
        open_workbook_auto(path.as_ref()).map_err(|e| AppError::Spreadsheet(e.to_string()))?;
    let range = workbook
        .worksheet_range_at(0)
        .ok_or_else(|| AppError::Spreadsheet("workbook has no worksheets".into()))?
        .map_err(|e| AppError::Spreadsheet(e.to_string()))?;
    let mut rows = range.rows();
    let headers: Vec<String> = rows
        .next()
        .ok_or_else(|| AppError::Spreadsheet("worksheet is empty".into()))?
        .iter()
        .map(cell_string)
        .collect();
    let records = rows.enumerate().map(|(index, row)| {
        let record = row.iter().map(cell_string).collect::<Vec<_>>();
        (index + 2, record)
    });
    parse_rows_xlsx(headers, records)
}

pub fn commit_students(
    database: &Database,
    actor: &UserContext,
    import: &StudentImport,
) -> AppResult<usize> {
    if !matches!(
        actor.role,
        Role::Principal | Role::Bursar | Role::AccountsClerk
    ) {
        return Err(AppError::PermissionDenied(
            "role cannot import students".into(),
        ));
    }
    if !import.issues.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "import contains {} validation error(s); no rows were saved",
            import.issues.len()
        )));
    }
    if import.students.is_empty() {
        return Err(AppError::InvalidInput(
            "import contains no student rows".into(),
        ));
    }
    database.transaction(|tx| {
        for student in &import.students {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM students WHERE admission_number=?1 COLLATE NOCASE)",
                [&student.admission_number],
                |row| row.get(0),
            )?;
            if exists {
                return Err(AppError::InvalidInput(format!(
                    "admission number {} already exists; no rows were saved",
                    student.admission_number
                )));
            }
        }
        for student in &import.students {
            tx.execute(
                "INSERT INTO students(id,admission_number,full_name,gender,form_class,stream,boarding_status,parent_name,phone,upi,academic_year)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                rusqlite::params![
                    new_id(), student.admission_number, student.full_name, student.gender,
                    student.form_class, student.stream, student.boarding_status.as_str(),
                    student.parent_name, student.phone, student.upi, student.academic_year
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
             VALUES (?1,?2,?3,?4,'students.imported','student_batch','bulk',?5)",
            rusqlite::params![
                new_id(), actor.id, actor.username, actor.role.as_str(),
                serde_json::json!({"count":import.students.len()}).to_string()
            ],
        )?;
        Ok(import.students.len())
    })
}

fn parse_rows(
    headers: StringRecord,
    rows: impl Iterator<Item = AppResult<(usize, StringRecord)>>,
) -> AppResult<StudentImport> {
    let normalized = headers.iter().map(normalize_header).collect::<Vec<_>>();
    let rows = rows
        .map(|row| row.map(|(index, record)| (index, record.iter().map(str::to_owned).collect())));
    parse_rows_normalized(normalized, rows)
}

fn parse_rows_xlsx(
    headers: Vec<String>,
    rows: impl Iterator<Item = (usize, Vec<String>)>,
) -> AppResult<StudentImport> {
    let normalized = headers
        .iter()
        .map(|h| normalize_header(h))
        .collect::<Vec<_>>();
    parse_rows_normalized(normalized, rows.map(Ok))
}

fn parse_rows_normalized(
    headers: Vec<String>,
    rows: impl Iterator<Item = AppResult<(usize, Vec<String>)>>,
) -> AppResult<StudentImport> {
    let admission = find_header(&headers, &["admissionnumber", "admno", "admissionno"]);
    let name = find_header(&headers, &["fullname", "name", "studentname"]);
    let form = find_header(&headers, &["formclass", "class", "form"]);
    let boarding = find_header(&headers, &["boardingstatus", "boarding", "status"]);
    let year = find_header(&headers, &["academicyear", "year"]);
    let required = [
        ("Admission Number", admission),
        ("Full Name", name),
        ("Form Class", form),
        ("Boarding Status", boarding),
        ("Academic Year", year),
    ];
    let mut issues = Vec::new();
    for (label, index) in required {
        if index.is_none() {
            issues.push(ImportIssue {
                row: 1,
                field: label.into(),
                message: "required column is missing".into(),
            });
        }
    }
    if !issues.is_empty() {
        return Ok(StudentImport {
            students: Vec::new(),
            issues,
        });
    }
    let mut students = Vec::new();
    let mut seen = HashSet::new();
    for row in rows {
        let (row_number, values) = row?;
        if values.iter().all(|v| v.trim().is_empty()) {
            continue;
        }
        let get = |index: Option<usize>| {
            index
                .and_then(|i| values.get(i))
                .map(|s| s.trim())
                .unwrap_or("")
        };
        let adm = get(admission).to_owned();
        let full_name = get(name).to_owned();
        let form_class = get(form).to_owned();
        let boarding_status = parse_boarding(get(boarding));
        let academic_year = get(year).parse::<i32>().ok();
        let mut row_valid = true;
        if adm.is_empty() || adm.len() > 64 {
            issues.push(issue(
                row_number,
                "Admission Number",
                "must be 1-64 characters",
            ));
            row_valid = false;
        } else if !seen.insert(adm.to_ascii_lowercase()) {
            issues.push(issue(
                row_number,
                "Admission Number",
                "duplicate admission number in this file",
            ));
            row_valid = false;
        }
        if full_name.is_empty() || full_name.len() > 160 {
            issues.push(issue(row_number, "Full Name", "must be 1–160 characters"));
            row_valid = false;
        }
        if form_class.is_empty() || form_class.len() > 40 {
            issues.push(issue(row_number, "Form Class", "must be 1–40 characters"));
            row_valid = false;
        }
        if boarding_status.is_none() {
            issues.push(issue(
                row_number,
                "Boarding Status",
                "must be Boarding or Day",
            ));
            row_valid = false;
        }
        if !matches!(academic_year, Some(2000..=2200)) {
            issues.push(issue(
                row_number,
                "Academic Year",
                "must be a year between 2000 and 2200",
            ));
            row_valid = false;
        }
        if !row_valid {
            continue;
        }
        students.push(NewStudent {
            admission_number: adm,
            full_name,
            gender: optional_cell(&values, find_header(&headers, &["gender"])),
            form_class,
            stream: optional_cell(&values, find_header(&headers, &["stream"])),
            boarding_status: boarding_status.expect("validated boarding status"),
            parent_name: optional_cell(
                &values,
                find_header(&headers, &["parentname", "guardianname"]),
            ),
            phone: optional_cell(
                &values,
                find_header(&headers, &["phone", "parentphone", "guardianphone"]),
            ),
            upi: optional_cell(&values, find_header(&headers, &["upi"])),
            academic_year: academic_year.expect("validated academic year"),
        });
    }
    Ok(StudentImport { students, issues })
}

fn normalize_header(header: &str) -> String {
    header
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn find_header(headers: &[String], aliases: &[&str]) -> Option<usize> {
    headers
        .iter()
        .position(|header| aliases.iter().any(|alias| header == alias))
}

fn parse_boarding(value: &str) -> Option<BoardingStatus> {
    match value.trim().to_ascii_lowercase().as_str() {
        "boarding" | "boarder" => Some(BoardingStatus::Boarding),
        "day" | "day scholar" | "dayscholar" => Some(BoardingStatus::Day),
        _ => None,
    }
}

fn optional_cell(values: &[String], index: Option<usize>) -> Option<String> {
    index
        .and_then(|i| values.get(i))
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn cell_string(value: &Data) -> String {
    match value {
        Data::Empty => String::new(),
        _ => value.to_string(),
    }
}

fn issue(row: usize, field: &str, message: &str) -> ImportIssue {
    ImportIssue {
        row,
        field: field.to_owned(),
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_import_rejects_duplicate_admission_numbers_and_reports_rows() {
        let input = "Adm No,Name,Class,Boarding,Year\nA001,Alex,Form 1,Boarding,2026\nA001,Bea,Form 1,Day,2026\n";
        let result = import_students_csv(input.as_bytes()).unwrap();
        assert_eq!(result.students.len(), 1);
        assert_eq!(result.issues[0].row, 3);
    }

    #[test]
    fn malformed_rows_are_reported_without_creating_records() {
        let input = "Admission Number,Full Name,Form Class,Boarding Status,Academic Year\n,Alex,,Train,2201\n";
        let result = import_students_csv(input.as_bytes()).unwrap();
        assert!(result.students.is_empty());
        assert!(result.issues.len() >= 4);
    }
}
