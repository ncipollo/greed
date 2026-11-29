use crate::platform::order::side::OrderSide;

const BASIS_POINTS_PER_UNIT: f64 = 10_000.0;

/// How far a fill landed from the price greed saw when it submitted the order, in basis points of
/// that reference price. Positive means a worse result for the trader: paying more on a buy or
/// receiving less on a sell. Negative means price improvement.
///
/// Returns `None` when either price isn't usable (not finite, or the reference isn't positive),
/// since the ratio would be meaningless.
pub fn slippage_bps(side: OrderSide, reference_price: f64, fill_price: f64) -> Option<f64> {
    if !reference_price.is_finite() || !fill_price.is_finite() || reference_price <= 0.0 {
        return None;
    }
    let difference = match side {
        OrderSide::Buy => fill_price - reference_price,
        OrderSide::Sell => reference_price - fill_price,
    };
    Some(difference / reference_price * BASIS_POINTS_PER_UNIT)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn buying_above_the_reference_is_positive_slippage() {
        let slippage = slippage_bps(OrderSide::Buy, 100.0, 100.10);

        assert!((slippage.unwrap() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn selling_below_the_reference_is_positive_slippage() {
        let slippage = slippage_bps(OrderSide::Sell, 100.0, 99.90);

        assert!((slippage.unwrap() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn price_improvement_is_negative() {
        let buy = slippage_bps(OrderSide::Buy, 100.0, 99.95).unwrap();
        let sell = slippage_bps(OrderSide::Sell, 100.0, 100.05).unwrap();

        assert!((buy + 5.0).abs() < 1e-9);
        assert!((sell + 5.0).abs() < 1e-9);
    }

    #[test]
    fn filling_at_the_reference_is_zero() {
        assert_eq!(slippage_bps(OrderSide::Buy, 50.0, 50.0), Some(0.0));
    }

    #[test]
    fn unusable_prices_have_no_slippage() {
        assert_eq!(slippage_bps(OrderSide::Buy, 0.0, 10.0), None);
        assert_eq!(slippage_bps(OrderSide::Buy, -1.0, 10.0), None);
        assert_eq!(slippage_bps(OrderSide::Buy, f64::NAN, 10.0), None);
        assert_eq!(slippage_bps(OrderSide::Sell, 10.0, f64::INFINITY), None);
    }
}
