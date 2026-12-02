use crate::{
    config::SecretSettings,
    db::Database,
    models::{new_id, Role, UserContext},
    AppError, AppResult,
};
use reqwest::{Client, Url};
use rusqlite::OptionalExtension;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, net::IpAddr, str::FromStr, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmsProvider {
    AfricasTalking,
    CelcomHostPinnacle,
    CustomRest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmsGatewayConfig {
    pub provider: SmsProvider,
    pub username: String,
    pub sender_id: Option<String>,
    pub endpoint: Option<String>,
    pub price_per_segment: Decimal,
}

#[derive(Debug, Clone)]
pub struct SmsRecipient {
    pub phone: String,
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmsStatus {
    Queued,
    Sent,
    Failed,
}

impl SmsStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sent => "sent",
            Self::Failed => "failed",
        }
    }
}

pub struct SmsService<'a> {
    database: &'a Database,
    client: Client,
}

impl<'a> SmsService<'a> {
    pub fn new(database: &'a Database) -> AppResult<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| {
                AppError::Configuration(format!("could not initialize SMS client: {e}"))
            })?;
        Ok(Self { database, client })
    }

    pub fn save_config(
        &self,
        actor: &UserContext,
        config: &SmsGatewayConfig,
        api_key: &str,
    ) -> AppResult<()> {
        if !matches!(actor.role, Role::Principal) {
            return Err(AppError::PermissionDenied(
                "only a principal can configure SMS provider credentials".into(),
            ));
        }
        if config.username.trim().is_empty() || api_key.trim().is_empty() {
            return Err(AppError::InvalidInput(
                "provider username and API key are required".into(),
            ));
        }
        if config.price_per_segment < Decimal::ZERO {
            return Err(AppError::InvalidInput(
                "SMS price cannot be negative".into(),
            ));
        }
        if let Some(endpoint) = &config.endpoint {
            validate_endpoint(endpoint)?;
        } else if matches!(
            config.provider,
            SmsProvider::CustomRest | SmsProvider::CelcomHostPinnacle
        ) {
            return Err(AppError::InvalidInput(
                "this provider requires an HTTPS endpoint".into(),
            ));
        }
        let value = serde_json::to_string(config)?;
        self.database.transaction(|tx| {
            tx.execute(
                "INSERT INTO settings(key,value,updated_by,updated_at)
                 VALUES ('sms.gateway',?1,?2,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_by=excluded.updated_by,updated_at=excluded.updated_at",
                rusqlite::params![value, actor.id],
            )?;
            tx.execute(
                "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
                 VALUES (?1,?2,?3,?4,'sms.gateway.changed','setting','sms.gateway',?5)",
                rusqlite::params![
                    new_id(), actor.id, actor.username, actor.role.as_str(),
                    serde_json::json!({"provider":format!("{:?}",config.provider),"username":config.username,"api_key":"[encrypted]"}).to_string()
                ],
            )?;
            Ok(())
        })?;
        SecretSettings::new(self.database).save(actor, "sms.gateway.api_key", api_key)
    }

    pub fn config(&self) -> AppResult<Option<SmsGatewayConfig>> {
        let connection = self.database.connection()?;
        let value: Option<String> = connection
            .query_row(
                "SELECT value FROM settings WHERE key='sms.gateway'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        value
            .map(|stored| serde_json::from_str(&stored).map_err(AppError::from))
            .transpose()
    }

    pub async fn send_template(
        &self,
        actor: &UserContext,
        template: &str,
        recipients: &[SmsRecipient],
    ) -> AppResult<Vec<(String, SmsStatus)>> {
        if !matches!(actor.role, Role::Principal | Role::Bursar) {
            return Err(AppError::PermissionDenied(
                "role cannot dispatch bulk SMS".into(),
            ));
        }
        if recipients.is_empty() || recipients.len() > 10_000 {
            return Err(AppError::InvalidInput(
                "SMS batch must contain between 1 and 10,000 recipients".into(),
            ));
        }
        let config = self
            .config()?
            .ok_or_else(|| AppError::Configuration("SMS gateway is not configured".into()))?;
        let api_key = SecretSettings::new(self.database)
            .load("sms.gateway.api_key")?
            .ok_or_else(|| AppError::Configuration("SMS API key is not configured".into()))?;
        let queued = recipients
            .iter()
            .map(|recipient| {
                Ok((
                    new_id(),
                    normalize_phone(&recipient.phone)?,
                    crate::messaging::render_template(template, &recipient.values)?,
                ))
            })
            .collect::<AppResult<Vec<_>>>()?;
        self.database.transaction(|tx| {
            for (id, phone, message) in &queued {
                tx.execute(
                    "INSERT INTO sms_outbox(id,recipient,message,status) VALUES (?1,?2,?3,'queued')",
                    rusqlite::params![id, phone, message],
                )?;
                tx.execute(
                    "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
                     VALUES (?1,?2,?3,?4,'sms.queued','sms',?5,?6)",
                    rusqlite::params![
                        new_id(), actor.id, actor.username, actor.role.as_str(), id,
                        serde_json::json!({"recipient":phone,"characters":message.chars().count()}).to_string()
                    ],
                )?;
            }
            Ok(())
        })?;
        let mut result = Vec::with_capacity(queued.len());
        for (id, phone, message) in queued {
            let attempt = self.send_one(&config, &api_key, &phone, &message).await;
            match attempt {
                Ok(provider_reference) => {
                    self.update_delivery(
                        actor,
                        &id,
                        SmsStatus::Sent,
                        provider_reference.as_deref(),
                        None,
                    )?;
                    result.push((id, SmsStatus::Sent));
                }
                Err(error) => {
                    self.update_delivery(
                        actor,
                        &id,
                        SmsStatus::Failed,
                        None,
                        Some(&error.to_string()),
                    )?;
                    result.push((id, SmsStatus::Failed));
                }
            }
        }
        Ok(result)
    }

    pub async fn retry(&self, actor: &UserContext, message_id: &str) -> AppResult<SmsStatus> {
        if !matches!(actor.role, Role::Principal | Role::Bursar) {
            return Err(AppError::PermissionDenied("role cannot retry SMS".into()));
        }

        let (recipient, message, status) = {
            let connection = self.database.connection()?;
            connection
                .query_row(
                    "SELECT recipient,message,status FROM sms_outbox WHERE id=?1",
                    [message_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .map_err(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => {
                        AppError::InvalidInput("SMS message not found".into())
                    }
                    other => AppError::Database(other),
                })?
        };
        if status != "failed" {
            return Err(AppError::InvalidInput(
                "only failed messages can be retried".into(),
            ));
        }
        let config = self
            .config()?
            .ok_or_else(|| AppError::Configuration("SMS gateway is not configured".into()))?;
        let api_key = SecretSettings::new(self.database)
            .load("sms.gateway.api_key")?
            .ok_or_else(|| AppError::Configuration("SMS API key is not configured".into()))?;
        match self.send_one(&config, &api_key, &recipient, &message).await {
            Ok(reference) => {
                self.update_delivery(
                    actor,
                    message_id,
                    SmsStatus::Sent,
                    reference.as_deref(),
                    None,
                )?;
                Ok(SmsStatus::Sent)
            }
            Err(error) => {
                self.update_delivery(
                    actor,
                    message_id,
                    SmsStatus::Failed,
                    None,
                    Some(&error.to_string()),
                )?;
                Err(error)
            }
        }
    }

    pub async fn send_payment_confirmation(
        &self,
        actor: &UserContext,
        phone: &str,
        message: &str,
    ) -> AppResult<SmsStatus> {
        if !matches!(actor.role, Role::System | Role::Principal | Role::Bursar) {
            return Err(AppError::PermissionDenied(
                "role cannot dispatch payment confirmations".into(),
            ));
        }
        let recipient = normalize_phone(phone)?;
        if message.trim().is_empty() || message.len() > 4096 {
            return Err(AppError::InvalidInput(
                "payment confirmation text is invalid".into(),
            ));
        }
        let config = self
            .config()?
            .ok_or_else(|| AppError::Configuration("SMS gateway is not configured".into()))?;
        let api_key = SecretSettings::new(self.database)
            .load("sms.gateway.api_key")?
            .ok_or_else(|| AppError::Configuration("SMS API key is not configured".into()))?;
        let id = new_id();
        self.database.transaction(|tx| {
            tx.execute(
                "INSERT INTO sms_outbox(id,recipient,message,status) VALUES (?1,?2,?3,'queued')",
                rusqlite::params![id, recipient, message],
            )?;
            tx.execute(
                "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,after_json)
                 VALUES (?1,?2,?3,?4,'sms.payment_confirmation_queued','sms',?5,?6)",
                rusqlite::params![
                    new_id(), actor.id, actor.username, actor.role.as_str(), id,
                    serde_json::json!({"recipient":recipient}).to_string()
                ],
            )?;
            Ok(())
        })?;
        match self.send_one(&config, &api_key, &recipient, message).await {
            Ok(reference) => {
                self.update_delivery(actor, &id, SmsStatus::Sent, reference.as_deref(), None)?;
                Ok(SmsStatus::Sent)
            }
            Err(error) => {
                self.update_delivery(
                    actor,
                    &id,
                    SmsStatus::Failed,
                    None,
                    Some(&error.to_string()),
                )?;
                Err(error)
            }
        }
    }

    async fn send_one(
        &self,
        config: &SmsGatewayConfig,
        api_key: &str,
        recipient: &str,
        message: &str,
    ) -> AppResult<Option<String>> {
        let endpoint = provider_endpoint(config)?;
        let response = match config.provider {
            SmsProvider::AfricasTalking => {
                let mut form = vec![
                    ("username", config.username.as_str()),
                    ("to", recipient),
                    ("message", message),
                ];
                if let Some(sender) = config.sender_id.as_deref() {
                    form.push(("from", sender));
                }
                self.client
                    .post(endpoint)
                    .header("apiKey", api_key)
                    .form(&form)
                    .send()
                    .await
            }
            SmsProvider::CelcomHostPinnacle | SmsProvider::CustomRest => {
                let mut body = serde_json::json!({
                    "username": config.username,
                    "api_key": api_key,
                    "to": recipient,
                    "message": message,
                    "sender_id": config.sender_id,
                });
                if matches!(config.provider, SmsProvider::CelcomHostPinnacle) {
                    body["provider"] = serde_json::Value::String("celcom_hostpinnacle".into());
                }
                self.client.post(endpoint).json(&body).send().await
            }
        }
        .map_err(|e| AppError::Integration(format!("SMS request failed: {e}")))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| AppError::Integration(format!("SMS response could not be read: {e}")))?;
        if !status.is_success() {
            return Err(AppError::Integration(format!(
                "SMS provider returned HTTP {status}: {}",
                truncate(&body, 300)
            )));
        }
        let provider_reference = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|json| {
                json.get("message_id")
                    .or_else(|| json.get("id"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            });
        Ok(provider_reference)
    }

    fn update_delivery(
        &self,
        actor: &UserContext,
        id: &str,
        status: SmsStatus,
        provider_reference: Option<&str>,
        error: Option<&str>,
    ) -> AppResult<()> {
        self.database.transaction(|tx| {
            let before: String = tx.query_row("SELECT status FROM sms_outbox WHERE id=?1", [id], |r| r.get(0))?;
            tx.execute(
                "UPDATE sms_outbox SET status=?1,provider_reference=?2,error_message=?3,attempts=attempts+1,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id=?4",
                rusqlite::params![status.as_str(), provider_reference, error.map(|e| truncate(e, 500)), id],
            )?;
            tx.execute(
                "INSERT INTO audit_logs(id,user_id,username,role,action,entity_type,entity_id,before_json,after_json)
                 VALUES (?1,?2,?3,?4,'sms.delivery_updated','sms',?5,?6,?7)",
                rusqlite::params![
                    new_id(), actor.id, actor.username, actor.role.as_str(), id,
                    serde_json::json!({"status":before}).to_string(),
                    serde_json::json!({"status":status.as_str(),"provider_reference":provider_reference,"error":error}).to_string()
                ],
            )?;
            Ok(())
        })
    }
}

pub fn normalize_phone(phone: &str) -> AppResult<String> {
    let clean = phone
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect::<String>();
    let normalized = if let Some(local) = clean.strip_prefix("0") {
        format!("+254{local}")
    } else if let Some(kenyan) = clean.strip_prefix("254") {
        format!("+254{kenyan}")
    } else if clean.starts_with("+254") {
        clean
    } else {
        return Err(AppError::InvalidInput(
            "phone must be a Kenyan mobile number".into(),
        ));
    };
    if normalized.len() != 13 || !normalized[4..].chars().all(|c| c.is_ascii_digit()) {
        return Err(AppError::InvalidInput(
            "phone must be a valid 9-digit Kenyan mobile number".into(),
        ));
    }
    Ok(normalized)
}

fn provider_endpoint(config: &SmsGatewayConfig) -> AppResult<Url> {
    let raw = match config.provider {
        SmsProvider::AfricasTalking => "https://api.africastalking.com/version1/messaging",
        SmsProvider::CelcomHostPinnacle | SmsProvider::CustomRest => config
            .endpoint
            .as_deref()
            .ok_or_else(|| AppError::Configuration("provider endpoint is not configured".into()))?,
    };
    validate_endpoint(raw)
}

fn validate_endpoint(raw: &str) -> AppResult<Url> {
    let url = Url::parse(raw)
        .map_err(|e| AppError::InvalidInput(format!("invalid SMS endpoint: {e}")))?;
    if url.scheme() != "https" || url.username() != "" || url.password().is_some() {
        return Err(AppError::InvalidInput(
            "SMS endpoint must be HTTPS and must not contain credentials".into(),
        ));
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host == "metadata.google.internal"
    {
        return Err(AppError::InvalidInput(
            "local and metadata endpoints are not allowed".into(),
        ));
    }
    if let Ok(ip) = IpAddr::from_str(&host) {
        let private = match ip {
            IpAddr::V4(v4) => {
                v4.is_private()
                    || v4.is_loopback()
                    || v4.is_link_local()
                    || v4.is_broadcast()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || v4.octets()[0] == 0
            }
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
        if private {
            return Err(AppError::InvalidInput(
                "SMS endpoint must use a public IP address".into(),
            ));
        }
    } else if !host.contains('.') {
        return Err(AppError::InvalidInput(
            "SMS endpoint must use a public DNS name".into(),
        ));
    }
    Ok(url)
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kenya_phone_numbers_are_normalized() {
        assert_eq!(normalize_phone("0712345678").unwrap(), "+254712345678");
        assert_eq!(normalize_phone("+254712345678").unwrap(), "+254712345678");
        assert!(normalize_phone("123").is_err());
    }

    #[test]
    fn endpoint_rejects_plain_http_and_local_destinations() {
        assert!(validate_endpoint("http://sms.example.com/send").is_err());
        assert!(validate_endpoint("https://127.0.0.1/send").is_err());
        assert!(validate_endpoint("https://sms.example.com/send").is_ok());
    }
}
