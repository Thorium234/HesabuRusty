use argon2::{
    password_hash::{
        rand_core::OsRng, PasswordHash, PasswordHasher as _, PasswordVerifier as _, SaltString,
    },
    Argon2,
};

use crate::{AppError, AppResult};

pub fn hash_password(password: &str) -> AppResult<String> {
    validate_password(password)?;
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| AppError::Crypto)
}

pub fn verify_password(password: &str, encoded_hash: &str) -> bool {
    if password.len() > 4096 {
        return false;
    }
    PasswordHash::new(encoded_hash).ok().is_some_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

pub(crate) fn validate_password(password: &str) -> AppResult<()> {
    if password.len() > 4096 {
        return Err(AppError::InvalidInput("password is too long".into()));
    }
    let characters = password.chars().count();
    if characters < 12 {
        return Err(AppError::InvalidInput(
            "password must be at least 12 characters".into(),
        ));
    }
    if characters > 1024 {
        return Err(AppError::InvalidInput("password is too long".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon_hashes_are_salted_and_verified() {
        let first = hash_password("a-long-password-2026").unwrap();
        let second = hash_password("a-long-password-2026").unwrap();
        assert_ne!(first, second);
        assert!(verify_password("a-long-password-2026", &first));
        assert!(!verify_password("wrong-password", &first));
    }

    #[test]
    fn short_password_is_rejected() {
        assert!(hash_password("short").is_err());
    }
}
