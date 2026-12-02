use crate::{
    auth::password::validate_password,
    db::Database,
    models::{new_id, Role, UserContext},
    AppError, AppResult,
};
use rusqlite::OptionalExtension;

use super::{hash_password, verify_password};

pub struct AuthenticationService<'a> {
    database: &'a Database,
}

impl<'a> AuthenticationService<'a> {
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    pub fn is_initialized(&self) -> AppResult<bool> {
        let connection = self.database.connection()?;
        Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?)
    }

    pub fn initialize_school(
        &self,
        principal_username: &str,
        principal_name: &str,
        principal_password: &str,
        bursar_username: &str,
        bursar_name: &str,
        bursar_password: &str,
        school_name: &str,
    ) -> AppResult<()> {
        validate_identity(principal_username, principal_name)?;
        validate_identity(bursar_username, bursar_name)?;
        validate_password(principal_password)?;
        validate_password(bursar_password)?;
        if principal_username.eq_ignore_ascii_case(bursar_username) {
            return Err(AppError::InvalidInput(
                "initial accounts must have different usernames".into(),
            ));
        }
        if school_name.trim().is_empty() {
            return Err(AppError::InvalidInput("school name is required".into()));
        }
        let principal_hash = hash_password(principal_password)?;
        let bursar_hash = hash_password(bursar_password)?;
        self.database.transaction(|tx| {
            let users_exist: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?;
            if users_exist {
                return Err(AppError::InvalidInput("initial setup has already been completed".into()));
            }
            tx.execute(
                "INSERT INTO users(id,username,display_name,role,password_hash)
                 VALUES (?1,?2,?3,'principal',?4)",
                rusqlite::params![new_id(), principal_username.trim(), principal_name.trim(), principal_hash],
            )?;
            tx.execute(
                "INSERT INTO users(id,username,display_name,role,password_hash)
                 VALUES (?1,?2,?3,'bursar',?4)",
                rusqlite::params![new_id(), bursar_username.trim(), bursar_name.trim(), bursar_hash],
            )?;
            tx.execute(
                "INSERT INTO settings(key,value) VALUES ('school.name',?1)",
                [school_name.trim()],
            )?;
            audit(
                tx,
                None,
                "setup.completed",
                "school",
                school_name.trim(),
                Some(serde_json::json!({"principal": principal_username.trim(), "bursar": bursar_username.trim()})),
            )?;
            Ok(())
        })
    }

    pub fn create_account(
        &self,
        actor: &UserContext,
        username: &str,
        display_name: &str,
        role: Role,
        password: &str,
    ) -> AppResult<String> {
        if !actor.role.can_manage_users() || role == Role::System {
            return Err(AppError::PermissionDenied(
                "only a principal can create staff accounts".into(),
            ));
        }
        validate_identity(username, display_name)?;
        validate_password(password)?;
        let password_hash = hash_password(password)?;
        let id = new_id();
        self.database.transaction(|tx| {
            tx.execute(
                "INSERT INTO users(id,username,display_name,role,password_hash)
                 VALUES (?1,?2,?3,?4,?5)",
                rusqlite::params![
                    id,
                    username.trim(),
                    display_name.trim(),
                    role.as_str(),
                    password_hash
                ],
            )?;
            audit(
                tx,
                Some(actor),
                "user.created",
                "user",
                &id,
                Some(serde_json::json!({"username": username.trim(), "role": role.as_str()})),
            )?;
            Ok(())
        })?;
        Ok(id)
    }

    pub fn login(&self, username: &str, password: &str) -> AppResult<UserContext> {
        let found = {
            let connection = self.database.connection()?;
            connection
                .query_row(
                    "SELECT id,username,display_name,role,password_hash FROM users
                     WHERE username=?1 COLLATE NOCASE AND active=1",
                    [username.trim()],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                        ))
                    },
                )
                .optional()?
        };
        let (id, username, display_name, role, password_hash) = match found {
            Some(found) if verify_password(password, &found.4) => found,
            _ => {
                self.database.transaction(|tx| {
                    audit_anonymous(tx, username, "login.failed", "authentication", "")?;
                    Ok(())
                })?;
                return Err(AppError::AuthenticationFailed);
            }
        };
        let role = parse_role(&role)?;
        let user = UserContext {
            id: Some(id),
            username,
            display_name,
            role,
        };
        self.database.transaction(|tx| {
            audit(
                tx,
                Some(&user),
                "login.succeeded",
                "authentication",
                &user.id.clone().unwrap_or_default(),
                None,
            )?;
            Ok(())
        })?;
        Ok(user)
    }

    pub fn change_password(
        &self,
        actor: &UserContext,
        current_password: &str,
        new_password: &str,
    ) -> AppResult<()> {
        let user_id = actor.id.as_deref().ok_or(AppError::AuthenticationFailed)?;
        validate_password(new_password)?;
        let hash = {
            let connection = self.database.connection()?;
            let stored: String = connection.query_row(
                "SELECT password_hash FROM users WHERE id=?1 AND active=1",
                [user_id],
                |r| r.get(0),
            )?;
            if !verify_password(current_password, &stored) {
                return Err(AppError::AuthenticationFailed);
            }
            stored
        };
        let new_hash = hash_password(new_password)?;
        self.database.transaction(|tx| {
            tx.execute(
                "UPDATE users SET password_hash=?1 WHERE id=?2",
                rusqlite::params![new_hash, user_id],
            )?;
            audit(
                tx,
                Some(actor),
                "password.changed",
                "user",
                user_id,
                Some(serde_json::json!({"password": "changed"})),
            )?;
            let _ = hash;
            Ok(())
        })
    }
}

fn validate_identity(username: &str, name: &str) -> AppResult<()> {
    if username.trim().len() < 3 || username.trim().len() > 64 {
        return Err(AppError::InvalidInput(
            "username must be between 3 and 64 characters".into(),
        ));
    }
    if name.trim().is_empty() || name.trim().len() > 120 {
        return Err(AppError::InvalidInput(
            "display name is required and must be at most 120 characters".into(),
        ));
    }
    Ok(())
}

fn parse_role(value: &str) -> AppResult<Role> {
    match value {
        "principal" => Ok(Role::Principal),
        "bursar" => Ok(Role::Bursar),
        "accounts_clerk" => Ok(Role::AccountsClerk),
        _ => Err(AppError::Configuration(
            "stored user role is invalid".into(),
        )),
    }
}

fn audit(
    tx: &rusqlite::Transaction<'_>,
    actor: Option<&UserContext>,
    action: &str,
    entity: &str,
    id: &str,
    after: Option<serde_json::Value>,
) -> AppResult<()> {
    let (user_id, username, role) = actor
        .map(|user| {
            (
                user.id.as_deref(),
                user.username.as_str(),
                user.role.as_str(),
            )
        })
        .unwrap_or((None, "system", "system"));
    tx.execute(
        "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        rusqlite::params![
            new_id(),
            user_id,
            username,
            role,
            action,
            entity,
            id,
            after.map(|v| v.to_string())
        ],
    )?;
    Ok(())
}

fn audit_anonymous(
    tx: &rusqlite::Transaction<'_>,
    username: &str,
    action: &str,
    entity: &str,
    id: &str,
) -> AppResult<()> {
    tx.execute(
        "INSERT INTO audit_logs(id,username,role,action,entity_type,entity_id,after_json)
         VALUES (?1,?2,'anonymous',?3,?4,?5,?6)",
        rusqlite::params![
            new_id(),
            username.trim(),
            action,
            entity,
            id,
            serde_json::json!({"result":"denied"}).to_string()
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    #[test]
    fn setup_login_account_creation_and_password_change_work() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("auth-test.db");
        let key = [42_u8; 32];
        let database = Database::open_with_key(&database_path, &key).unwrap();
        let service = AuthenticationService::new(&database);
        service
            .initialize_school(
                "principal1",
                "School Principal",
                "A-strong-principal-password-2026",
                "bursar1",
                "School Bursar",
                "A-strong-bursar-password-2026",
                "Kikai Secondary School",
            )
            .unwrap();

        let principal = service
            .login("PRINCIPAL1", "A-strong-principal-password-2026")
            .unwrap();
        assert_eq!(principal.role, Role::Principal);
        assert!(matches!(
            service.login("principal1", "incorrect-password"),
            Err(AppError::AuthenticationFailed)
        ));

        service
            .create_account(
                &principal,
                "clerk1",
                "Accounts Clerk",
                Role::AccountsClerk,
                "A-strong-clerk-password-2026",
            )
            .unwrap();
        service
            .change_password(
                &principal,
                "A-strong-principal-password-2026",
                "A-new-principal-password-2026",
            )
            .unwrap();
        assert!(matches!(
            service.login("principal1", "A-strong-principal-password-2026"),
            Err(AppError::AuthenticationFailed)
        ));
        assert_eq!(
            service
                .login("principal1", "A-new-principal-password-2026")
                .unwrap()
                .role,
            Role::Principal
        );
        assert_eq!(
            service
                .login("clerk1", "A-strong-clerk-password-2026")
                .unwrap()
                .role,
            Role::AccountsClerk
        );
    }
}
