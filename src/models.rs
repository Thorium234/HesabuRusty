use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Principal,
    Bursar,
    AccountsClerk,
    System,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Principal => "principal",
            Self::Bursar => "bursar",
            Self::AccountsClerk => "accounts_clerk",
            Self::System => "system",
        }
    }

    pub fn can_manage_users(self) -> bool {
        matches!(self, Self::Principal)
    }

    pub fn can_post_receipts(self) -> bool {
        matches!(
            self,
            Self::Principal | Self::Bursar | Self::AccountsClerk | Self::System
        )
    }

    pub fn can_reconcile(self) -> bool {
        matches!(self, Self::Principal | Self::Bursar)
    }

    pub fn can_approve_vouchers(self) -> bool {
        matches!(self, Self::Principal)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserContext {
    pub id: Option<String>,
    pub username: String,
    pub display_name: String,
    pub role: Role,
}

impl UserContext {
    pub fn system() -> Self {
        Self {
            id: None,
            username: "payment-callback".to_owned(),
            display_name: "Payment callback".to_owned(),
            role: Role::System,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Student {
    pub id: String,
    pub admission_number: String,
    pub full_name: String,
    pub gender: Option<String>,
    pub form_class: String,
    pub stream: Option<String>,
    pub boarding_status: BoardingStatus,
    pub parent_name: Option<String>,
    pub phone: Option<String>,
    pub upi: Option<String>,
    pub academic_year: i32,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewStudent {
    pub admission_number: String,
    pub full_name: String,
    pub gender: Option<String>,
    pub form_class: String,
    pub stream: Option<String>,
    pub boarding_status: BoardingStatus,
    pub parent_name: Option<String>,
    pub phone: Option<String>,
    pub upi: Option<String>,
    pub academic_year: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoardingStatus {
    Boarding,
    Day,
}

impl BoardingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Boarding => "boarding",
            Self::Day => "day",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Term {
    One,
    Two,
    Three,
}

impl Term {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::One => "term_1",
            Self::Two => "term_2",
            Self::Three => "term_3",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Votehead {
    pub code: String,
    pub name: String,
    pub boarding_status: BoardingStatus,
    pub academic_year: i32,
    pub term: Term,
    pub amount: Decimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaymentMethod {
    BankSlip,
    Mpesa,
    Cash,
}

impl PaymentMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BankSlip => "bank_slip",
            Self::Mpesa => "mpesa",
            Self::Cash => "cash",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptRequest {
    pub student_id: String,
    pub reference: String,
    pub paid_at: NaiveDate,
    pub amount: Decimal,
    pub method: PaymentMethod,
    pub payer_details: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub id: String,
    pub receipt_number: String,
    pub student_id: String,
    pub reference: String,
    pub paid_at: NaiveDate,
    pub amount: Decimal,
    pub method: PaymentMethod,
    pub posted_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoucherRequest {
    pub payee: String,
    pub description: String,
    pub amount: Decimal,
    pub reference: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub actor: UserContext,
    pub action: String,
    pub entity_type: String,
    pub entity_id: String,
    pub before: Option<serde_json::Value>,
    pub after: Option<serde_json::Value>,
    pub timestamp: String,
}

impl AuditEvent {
    pub fn new(actor: UserContext, action: &str, entity_type: &str, entity_id: &str) -> Self {
        Self {
            actor,
            action: action.to_owned(),
            entity_type: entity_type.to_owned(),
            entity_id: entity_id.to_owned(),
            before: None,
            after: None,
            timestamp: Utc::now().to_rfc3339(),
        }
    }
}

pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}
