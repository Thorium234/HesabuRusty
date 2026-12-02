pub mod accounting;
pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod imports;
pub mod integrations;
pub mod messaging;
pub mod models;
pub mod money;
pub mod reporting;
pub mod students;

pub use error::{AppError, AppResult};
