use crate::{
    db::Database,
    models::{new_id, BoardingStatus, NewStudent, Role, Student, UserContext},
    AppError, AppResult,
};
use rusqlite::OptionalExtension;

pub struct StudentService<'a> {
    database: &'a Database,
}

impl<'a> StudentService<'a> {
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    pub fn add(&self, actor: &UserContext, student: &NewStudent) -> AppResult<String> {
        require_student_writer(actor)?;
        validate_student(student)?;
        let id = new_id();
        self.database.transaction(|tx| {
            tx.execute(
                "INSERT INTO students(id,admission_number,full_name,gender,form_class,stream,boarding_status,parent_name,phone,upi,academic_year)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                rusqlite::params![
                    id, student.admission_number.trim(), student.full_name.trim(), student.gender,
                    student.form_class.trim(), student.stream, student.boarding_status.as_str(),
                    student.parent_name, student.phone, student.upi, student.academic_year
                ],
            )?;
            audit(tx, actor, "student.created", &id, None, Some(serde_json::to_value(student)?))?;
            Ok(())
        })?;
        Ok(id)
    }

    pub fn update(&self, actor: &UserContext, id: &str, student: &NewStudent) -> AppResult<()> {
        require_student_writer(actor)?;
        validate_student(student)?;
        self.database.transaction(|tx| {
            let before = load_snapshot(tx, id)?;
            tx.execute(
                "UPDATE students SET admission_number=?1,full_name=?2,gender=?3,form_class=?4,stream=?5,
                    boarding_status=?6,parent_name=?7,phone=?8,upi=?9,academic_year=?10 WHERE id=?11",
                rusqlite::params![
                    student.admission_number.trim(), student.full_name.trim(), student.gender,
                    student.form_class.trim(), student.stream, student.boarding_status.as_str(),
                    student.parent_name, student.phone, student.upi, student.academic_year, id
                ],
            )?;
            audit(tx, actor, "student.updated", id, Some(before), Some(serde_json::to_value(student)?))?;
            Ok(())
        })
    }

    pub fn deactivate(&self, actor: &UserContext, id: &str) -> AppResult<()> {
        require_student_writer(actor)?;
        self.database.transaction(|tx| {
            let before = load_snapshot(tx, id)?;
            tx.execute("UPDATE students SET active=0 WHERE id=?1", [id])?;
            audit(
                tx,
                actor,
                "student.deactivated",
                id,
                Some(before),
                Some(serde_json::json!({"active":false})),
            )?;
            Ok(())
        })
    }

    pub fn find(&self, id: &str) -> AppResult<Option<Student>> {
        let connection = self.database.connection()?;
        connection.query_row(
            "SELECT id,admission_number,full_name,gender,form_class,stream,boarding_status,parent_name,phone,upi,academic_year,active
             FROM students WHERE id=?1",
            [id],
            student_row,
        ).optional().map_err(Into::into)
    }

    pub fn search(
        &self,
        query: &str,
        form_class: Option<&str>,
        active_only: bool,
    ) -> AppResult<Vec<Student>> {
        let trimmed = query.trim();
        if trimmed.len() > 160 {
            return Err(AppError::InvalidInput(
                "student search text is too long".into(),
            ));
        }
        let sql = String::from(
            "SELECT id,admission_number,full_name,gender,form_class,stream,boarding_status,parent_name,phone,upi,academic_year,active
             FROM students WHERE (?1='' OR admission_number LIKE ?2 ESCAPE '\\' OR full_name LIKE ?2 ESCAPE '\\')
               AND (?3 IS NULL OR form_class=?3) AND (?4=0 OR active=1)
             ORDER BY admission_number LIMIT 500",
        );
        let like = format!("%{}%", escape_like(trimmed));
        let form_owned = form_class.map(str::to_owned);
        let connection = self.database.connection()?;
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(
            rusqlite::params![trimmed, like, form_owned, i64::from(active_only)],
            student_row,
        )?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }
}

fn require_student_writer(actor: &UserContext) -> AppResult<()> {
    if matches!(
        actor.role,
        Role::Principal | Role::Bursar | Role::AccountsClerk
    ) {
        Ok(())
    } else {
        Err(AppError::PermissionDenied(
            "role cannot manage student records".into(),
        ))
    }
}

fn validate_student(student: &NewStudent) -> AppResult<()> {
    if student.admission_number.trim().is_empty() || student.admission_number.trim().len() > 64 {
        return Err(AppError::InvalidInput(
            "admission number is required and must be at most 64 characters".into(),
        ));
    }
    if student.full_name.trim().is_empty() || student.full_name.trim().len() > 160 {
        return Err(AppError::InvalidInput(
            "student name is required and must be at most 160 characters".into(),
        ));
    }
    if student.form_class.trim().is_empty() || student.form_class.trim().len() > 40 {
        return Err(AppError::InvalidInput(
            "form/class is required and must be at most 40 characters".into(),
        ));
    }
    if !(2000..=2200).contains(&student.academic_year) {
        return Err(AppError::InvalidInput(
            "academic year is outside supported range".into(),
        ));
    }
    if student.phone.as_ref().is_some_and(|phone| phone.len() > 32) {
        return Err(AppError::InvalidInput("phone number is too long".into()));
    }
    Ok(())
}

fn student_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Student> {
    let boarding: String = row.get(6)?;
    Ok(Student {
        id: row.get(0)?,
        admission_number: row.get(1)?,
        full_name: row.get(2)?,
        gender: row.get(3)?,
        form_class: row.get(4)?,
        stream: row.get(5)?,
        boarding_status: if boarding == "boarding" {
            BoardingStatus::Boarding
        } else {
            BoardingStatus::Day
        },
        parent_name: row.get(7)?,
        phone: row.get(8)?,
        upi: row.get(9)?,
        academic_year: row.get(10)?,
        active: row.get::<_, i64>(11)? == 1,
    })
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn load_snapshot(tx: &rusqlite::Transaction<'_>, id: &str) -> AppResult<serde_json::Value> {
    let snapshot: Option<String> = tx
        .query_row(
            "SELECT json_object(
            'admission_number',admission_number,'full_name',full_name,'form_class',form_class,
            'stream',stream,'boarding_status',boarding_status,'parent_name',parent_name,
            'phone',phone,'upi',upi,'active',active)
         FROM students WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    snapshot
        .map(|value| serde_json::from_str(&value).map_err(Into::into))
        .transpose()?
        .ok_or_else(|| AppError::InvalidInput("student not found".into()))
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
         VALUES (?1,?2,?3,?4,?5,'student',?6,?7,?8)",
        rusqlite::params![
            new_id(), actor.id, actor.username, actor.role.as_str(), action, id,
            before.map(|v| v.to_string()), after.map(|v| v.to_string())
        ],
    )?;
    Ok(())
}
