use crate::{
    accounting::ReceiptService,
    config::AppSettings,
    db::Database,
    messaging::SmsService,
    models::{PaymentMethod, ReceiptRequest, UserContext},
    AppError, AppResult,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use chrono::{NaiveDate, NaiveDateTime};
use hmac::{Hmac, Mac};
use reqwest::{Client, Url};
use rusqlite::OptionalExtension;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::watch};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PaymentCallback {
    #[serde(
        rename = "BillRefNumber",
        alias = "bill_ref_number",
        alias = "admission_number"
    )]
    pub admission_number: String,
    #[serde(rename = "TransID", alias = "transaction_id", alias = "reference")]
    pub transaction_id: String,
    #[serde(rename = "TransAmount", alias = "amount")]
    pub amount: String,
    #[serde(rename = "TransTime", alias = "transaction_time")]
    pub transaction_time: String,
    #[serde(default, rename = "MSISDN", alias = "phone")]
    pub phone: Option<String>,
    #[serde(default, rename = "FirstName", alias = "payer")]
    pub payer: Option<String>,
}

#[derive(Clone)]
struct CallbackState {
    database: Arc<Database>,
    secret: Arc<Vec<u8>>,
}

pub async fn run_payment_listener(
    database: Arc<Database>,
    secret: String,
    address: SocketAddr,
) -> AppResult<()> {
    if secret.len() < 32 {
        return Err(AppError::Configuration(
            "payment callback secret must contain at least 32 bytes".into(),
        ));
    }
    let state = CallbackState {
        database,
        secret: Arc::new(secret.into_bytes()),
    };
    let app = Router::new()
        .route("/api/v1/payments/callback", post(payment_callback))
        .with_state(state);
    let listener = TcpListener::bind(address)
        .await
        .map_err(|e| AppError::Integration(format!("payment listener could not bind: {e}")))?;
    axum::serve(listener, app)
        .await
        .map_err(|e| AppError::Integration(format!("payment listener failed: {e}")))
}

async fn payment_callback(
    State(state): State<CallbackState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let signature = headers
        .get("x-kikai-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_signature(&state.secret, &body, signature) {
        return (StatusCode::UNAUTHORIZED, "invalid callback signature").into_response();
    }
    let event: PaymentCallback = match serde_json::from_slice(&body) {
        Ok(event) => event,
        Err(_) => return (StatusCode::BAD_REQUEST, "invalid callback payload").into_response(),
    };
    match process_payment(state.database.clone(), &event).await {
        Ok(receipt_id) => (
            StatusCode::OK,
            Json(serde_json::json!({"accepted":true,"receipt_id":receipt_id})),
        )
            .into_response(),
        Err(AppError::InvalidInput(message)) => {
            (StatusCode::UNPROCESSABLE_ENTITY, message).into_response()
        }
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

pub async fn run_cloud_poller(
    database: Arc<Database>,
    endpoint: Url,
    relay_secret: String,
    interval: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> AppResult<()> {
    if endpoint.scheme() != "https"
        || endpoint.username() != ""
        || endpoint.password().is_some()
        || endpoint
            .host_str()
            .is_none_or(|host| host == "localhost" || host.ends_with(".local"))
        || relay_secret.len() < 32
        || interval < Duration::from_secs(30)
    {
        return Err(AppError::Configuration("cloud polling requires HTTPS, a 32-byte secret, and an interval of at least 30 seconds".into()));
    }
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| AppError::Configuration(format!("could not initialize sync client: {e}")))?;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(interval) => {
                let timestamp = chrono::Utc::now().timestamp().to_string();
                let payload = format!("GET\n{}\n{}", endpoint.path(), timestamp);
                let signature = sign(&relay_secret, payload.as_bytes())?;
                let response = client.get(endpoint.clone())
                    .header("x-kikai-sync-timestamp", timestamp)
                    .header("x-kikai-sync-signature", signature)
                    .send().await
                    .map_err(|e| AppError::Integration(format!("cloud payment poll failed: {e}")))?;
                if !response.status().is_success() {
                    return Err(AppError::Integration(format!("cloud relay returned HTTP {}", response.status())));
                }
                let response_signature = response.headers()
                    .get("x-kikai-signature")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let event_body = response.bytes().await
                    .map_err(|e| AppError::Integration(format!("cloud relay response failed: {e}")))?;
                if event_body.len() > 2 * 1024 * 1024 {
                    return Err(AppError::Integration("cloud relay response exceeded 2 MiB".into()));
                }
                if !verify_signature(relay_secret.as_bytes(), &event_body, &response_signature) {
                    return Err(AppError::Integration("cloud relay response signature is invalid".into()));
                }
                let events: Vec<PaymentCallback> = serde_json::from_slice(&event_body)
                    .map_err(|e| AppError::Integration(format!("cloud relay payload is invalid: {e}")))?;
                for event in events {
                    process_payment(database.clone(), &event).await?;
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return Ok(());
                }
            }
        }
    }
}

fn apply_payment(database: &Database, event: &PaymentCallback) -> AppResult<(String, bool)> {
    let admission = event.admission_number.trim();
    let reference = event.transaction_id.trim();
    if admission.is_empty() || admission.len() > 64 || reference.is_empty() || reference.len() > 128
    {
        return Err(AppError::InvalidInput(
            "payment callback is missing a valid admission number or transaction reference".into(),
        ));
    }
    let amount = event
        .amount
        .trim()
        .parse::<Decimal>()
        .map_err(|_| AppError::InvalidInput("payment callback amount is invalid".into()))?;
    let paid_at = parse_transaction_time(&event.transaction_time)?;
    let student_id: Option<String> = {
        let connection = database.connection()?;
        connection
            .query_row(
                "SELECT id FROM students WHERE admission_number=?1 COLLATE NOCASE AND active=1",
                [admission],
                |r| r.get(0),
            )
            .optional()?
    };
    let student_id = student_id.ok_or_else(|| {
        AppError::InvalidInput("payment callback admission number was not found".into())
    })?;
    let actor = UserContext::system();
    match ReceiptService::new(database).post(
        &actor,
        &ReceiptRequest {
            student_id: student_id.clone(),
            reference: reference.to_owned(),
            paid_at,
            amount,
            method: PaymentMethod::Mpesa,
            payer_details: event.payer.clone().or_else(|| event.phone.clone()),
        },
    ) {
        Ok(receipt) => Ok((receipt.id, true)),
        Err(AppError::InvalidInput(message)) if message.contains("already been posted") => {
            let connection = database.connection()?;
            connection
                .query_row(
                    "SELECT id FROM receipts WHERE reference=?1 COLLATE NOCASE AND status='posted'
                 AND student_id=?2 AND amount_cents=?3",
                    rusqlite::params![reference, student_id, crate::money::to_cents(amount)?],
                    |r| r.get(0),
                )
                .optional()?
                .map(|id| (id, false))
                .ok_or_else(|| {
                    AppError::InvalidInput(
                        "callback reference already exists with different payment details".into(),
                    )
                })
        }
        Err(error) => Err(error),
    }
}

async fn process_payment(database: Arc<Database>, event: &PaymentCallback) -> AppResult<String> {
    let (receipt_id, newly_posted) = apply_payment(&database, event)?;
    if newly_posted {
        let settings = AppSettings::load(&database)?;
        if settings.confirmation_sms_enabled {
            if let Err(error) = send_confirmation(&database, &receipt_id).await {
                log_confirmation_failure(&database, &receipt_id, &error)?;
                eprintln!("Receipt {receipt_id} posted, but confirmation SMS failed: {error}");
            }
        }
    }
    Ok(receipt_id)
}

async fn send_confirmation(database: &Database, receipt_id: &str) -> AppResult<()> {
    let (phone, student_name, admission, amount): (Option<String>, String, String, i64) = {
        let connection = database.connection()?;
        connection.query_row(
            "SELECT s.phone,s.full_name,s.admission_number,r.amount_cents
             FROM receipts r JOIN students s ON s.id=r.student_id WHERE r.id=?1",
            [receipt_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
    };
    let phone = phone
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            AppError::InvalidInput("student record has no parent phone number".into())
        })?;
    let settings = AppSettings::load(database)?;
    let message = format!(
        "Payment received for {student_name} ({admission}). Amount KSh {:.2}. Thank you, {}.",
        crate::money::from_cents(amount),
        settings.school.name
    );
    SmsService::new(database)?
        .send_payment_confirmation(&UserContext::system(), &phone, &message)
        .await?;
    Ok(())
}

fn log_confirmation_failure(
    database: &Database,
    receipt_id: &str,
    error: &AppError,
) -> AppResult<()> {
    database.transaction(|tx| {
        tx.execute(
            "INSERT INTO audit_logs(id,username,role,action,entity_type,entity_id,after_json)
             VALUES (?1,'payment-callback','system','sms.payment_confirmation_failed','receipt',?2,?3)",
            rusqlite::params![
                crate::models::new_id(), receipt_id,
                serde_json::json!({"error":error.to_string()}).to_string()
            ],
        )?;
        Ok(())
    })
}

fn parse_transaction_time(value: &str) -> AppResult<NaiveDate> {
    ["%Y%m%d%H%M%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d"]
        .iter()
        .find_map(|format| {
            NaiveDateTime::parse_from_str(value, format)
                .ok()
                .map(|date| date.date())
                .or_else(|| NaiveDate::parse_from_str(value, format).ok())
        })
        .ok_or_else(|| {
            AppError::InvalidInput("payment callback transaction time is invalid".into())
        })
}

fn verify_signature(secret: &[u8], body: &[u8], signature: &str) -> bool {
    let Ok(signature_bytes) = hex::decode(signature) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&signature_bytes).is_ok()
}

fn sign(secret: &str, body: &[u8]) -> AppResult<String> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).map_err(|_| AppError::Crypto)?;
    mac.update(body);
    Ok(hex::encode(mac.finalize().into_bytes()))
}
