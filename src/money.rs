use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::{AppError, AppResult};

pub fn to_cents(amount: Decimal) -> AppResult<i64> {
    if amount <= Decimal::ZERO || amount.normalize().scale() > 2 {
        return Err(AppError::InvalidInput(
            "amount must be positive and have no more than two decimal places".into(),
        ));
    }
    (amount * Decimal::from(100))
        .to_i64()
        .ok_or_else(|| AppError::InvalidInput("amount is outside the supported range".into()))
}

pub fn from_cents(cents: i64) -> Decimal {
    Decimal::new(cents, 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn currency_uses_integer_cents_and_rejects_fractional_cent() {
        assert_eq!(
            to_cents(Decimal::from_str("40500.00").unwrap()).unwrap(),
            4_050_000
        );
        assert!(to_cents(Decimal::from_str("1.001").unwrap()).is_err());
        assert!(to_cents(Decimal::ZERO).is_err());
    }
}
