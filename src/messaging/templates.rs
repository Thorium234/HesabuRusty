use crate::{AppError, AppResult};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmsPreview {
    pub message: String,
    pub characters: usize,
    pub segments: usize,
    pub estimated_cost: Decimal,
    pub unicode: bool,
}

pub fn render_template(template: &str, values: &BTreeMap<String, String>) -> AppResult<String> {
    if template.len() > 4096 {
        return Err(AppError::InvalidInput(
            "SMS template exceeds 4,096 bytes".into(),
        ));
    }
    let mut rendered = String::with_capacity(template.len());
    let mut cursor = 0;
    while let Some(open_relative) = template[cursor..].find('{') {
        let open = cursor + open_relative;
        rendered.push_str(&template[cursor..open]);
        let close = template[open + 1..]
            .find('}')
            .map(|offset| open + 1 + offset)
            .ok_or_else(|| {
                AppError::InvalidInput("SMS template contains an unmatched '{'".into())
            })?;
        let key = template[open + 1..close].trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(AppError::InvalidInput(format!(
                "invalid SMS placeholder: {{{key}}}"
            )));
        }
        let value = values
            .get(key)
            .ok_or_else(|| AppError::InvalidInput(format!("missing SMS value for '{key}'")))?;
        rendered.push_str(value);
        cursor = close + 1;
    }
    rendered.push_str(&template[cursor..]);
    if rendered.trim().is_empty() {
        return Err(AppError::InvalidInput("rendered SMS is empty".into()));
    }
    Ok(rendered)
}

pub fn preview(
    template: &str,
    values: &BTreeMap<String, String>,
    price_per_segment: Decimal,
) -> AppResult<SmsPreview> {
    if price_per_segment < Decimal::ZERO {
        return Err(AppError::InvalidInput(
            "SMS segment price cannot be negative".into(),
        ));
    }
    let message = render_template(template, values)?;
    let (segments, unicode) = segment_count(&message);
    Ok(SmsPreview {
        characters: message.chars().count(),
        estimated_cost: price_per_segment * Decimal::from(segments),
        segments,
        unicode,
        message,
    })
}

fn segment_count(message: &str) -> (usize, bool) {
    let gsm_units = message.chars().try_fold(0_usize, |units, character| {
        let weight = if GSM_BASIC.contains(character) {
            1
        } else if GSM_EXTENDED.contains(character) {
            2
        } else {
            return None;
        };
        Some(units + weight)
    });
    match gsm_units {
        Some(units) if units <= 160 => (1, false),
        Some(units) => (units.div_ceil(153), false),
        None => {
            let units = message.encode_utf16().count();
            if units <= 70 {
                (1, true)
            } else {
                (units.div_ceil(67), true)
            }
        }
    }
}

const GSM_BASIC: &str = "@£$¥èéùìòÇ\nØø\rÅåΔ_ΦΓΛΩΠΨΣΘΞÆæßÉ !\"#¤%&'()*+,-./0123456789:;<=>?¡ABCDEFGHIJKLMNOPQRSTUVWXYZÄÖÑÜ§¿abcdefghijklmnopqrstuvwxyzäöñüà";
const GSM_EXTENDED: &str = "^{}\\[~]|€";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_fee_template_and_counts_segments() {
        let values = BTreeMap::from([
            ("student_name".into(), "Amina".into()),
            ("term_balance".into(), "12,500".into()),
        ]);
        let result = preview(
            "Hello {student_name}, your fee balance is KSh {term_balance}.",
            &values,
            Decimal::new(1, 0),
        )
        .unwrap();
        assert!(result.message.contains("Amina"));
        assert_eq!(result.segments, 1);
        assert!(!result.unicode);
    }

    #[test]
    fn missing_placeholders_and_unmatched_braces_are_errors() {
        assert!(render_template("Hello {parent_name}", &BTreeMap::new()).is_err());
        assert!(render_template("Hello {student_name", &BTreeMap::new()).is_err());
    }

    #[test]
    fn unicode_multipart_uses_ucs2_capacity() {
        let message = "🙂".repeat(36);
        assert_eq!(segment_count(&message), (2, true));
    }
}
