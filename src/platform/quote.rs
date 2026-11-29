use std::fmt::{Display, Formatter};

use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;

use crate::asset::AssetSymbol;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Quote {
    pub time: DateTime<Utc>,
    /// The ask price.
    /// The ask is the lowest price where someone is willing to sell a share.
    pub ask_price: f64,
    /// The ask size.
    pub ask_size: u64,
    /// The bid price.
    /// The bid represents the highest price someone is willing to pay for a share.
    pub bid_price: f64,
    /// The bid size.
    pub bid_size: u64,
    pub symbol: AssetSymbol,
}

impl Quote {
    pub fn spread(&self) -> f64 {
        self.ask_price - self.bid_price
    }

    pub fn spread_percent(&self) -> f64 {
        if !self.valid_ask() {
            return Default::default();
        }

        let spread = self.spread();
        (spread / self.ask_price) * 100.0
    }

    /// The midpoint of the bid and ask, or whichever side is valid when only one is. `None` when
    /// neither side has a price.
    pub fn mid_price(&self) -> Option<f64> {
        match (self.valid_bid(), self.valid_ask()) {
            (true, true) => Some((self.bid_price + self.ask_price) / 2.0),
            (true, false) => Some(self.bid_price),
            (false, true) => Some(self.ask_price),
            (false, false) => None,
        }
    }

    pub fn valid_ask(&self) -> bool {
        self.ask_price > 0.0
    }

    pub fn valid_bid(&self) -> bool {
        self.bid_price > 0.0
    }

    pub fn fmt_time<TZ: TimeZone>(&self, time_zone: &TZ) -> String
    where
        TZ::Offset: Display,
    {
        self.time
            .with_timezone(time_zone)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    }

    #[cfg(test)]
    pub fn fixture(symbol: AssetSymbol) -> Self {
        Self {
            time: Default::default(),
            ask_price: 200.0,
            ask_size: 1,
            bid_price: 100.0,
            bid_size: 1,
            symbol,
        }
    }
}

impl Display for Quote {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let ask = self.ask_price;
        let bid = self.bid_price;
        let spread = self.spread();
        let spread_percent = self.spread_percent();
        write!(
            f,
            "{} ask: {:.2}, bid: {:.2}, spread: {:.2} ({:.2}%)",
            self.symbol, ask, bid, spread, spread_percent
        )
    }
}

#[cfg(test)]
mod test {
    use crate::asset::AssetSymbol;
    use crate::platform::quote::Quote;
    use approx::assert_relative_eq;
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    #[test]
    fn serialize() {
        let quote = Quote {
            time: Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap(),
            ask_price: 200.0,
            ask_size: 3,
            bid_price: 100.0,
            bid_size: 5,
            symbol: AssetSymbol::new("vti"),
        };

        let json = serde_json::to_value(&quote).expect("failed to serialize");
        let expected = json!({
            "time": "2026-01-01T12:00:00Z",
            "ask_price": 200.0,
            "ask_size": 3,
            "bid_price": 100.0,
            "bid_size": 5,
            "symbol": "vti",
        });

        assert_eq!(json, expected)
    }

    #[test]
    fn display() {
        let quote = Quote {
            ask_price: 200.456,
            bid_price: 100.123,
            symbol: AssetSymbol::new("vti"),
            ..Default::default()
        };
        let display = format!("{}", quote);
        let expected = "VTI ask: 200.46, bid: 100.12, spread: 100.33 (50.05%)";
        assert_eq!(display, expected)
    }

    #[test]
    fn fmt_time_with_time_zone() {
        let quote = Quote {
            time: Utc.with_ymd_and_hms(2026, 1, 1, 12, 30, 0).unwrap(),
            ..Default::default()
        };
        assert_eq!(quote.fmt_time(&Utc), "2026-01-01 12:30");
    }

    #[test]
    fn spread() {
        let quote = create_spread_quote();
        let expected = 0.05;
        assert_relative_eq!(quote.spread(), expected, max_relative = 0.001);
    }

    #[test]
    fn spread_percent() {
        let quote = create_spread_quote();
        let expected = 0.5;
        assert_relative_eq!(quote.spread_percent(), expected, max_relative = 0.001)
    }

    #[test]
    fn spread_percent_invalid_ask() {
        let mut quote = create_spread_quote();
        quote.ask_price = Default::default();

        let expected = 0.0;
        assert_eq!(quote.spread_percent(), expected)
    }

    #[test]
    fn valid_ask_invalid() {
        let quote = Quote {
            ask_price: 0.0,
            ..Default::default()
        };
        assert!(!quote.valid_ask())
    }

    #[test]
    fn valid_ask_valid() {
        let quote = Quote {
            ask_price: 10.0,
            ..Default::default()
        };
        assert!(quote.valid_ask())
    }

    #[test]
    fn valid_bid_invalid() {
        let quote = Quote {
            bid_price: 0.0,
            ..Default::default()
        };
        assert!(!quote.valid_bid())
    }

    #[test]
    fn valid_bid_valid() {
        let quote = Quote {
            bid_price: 10.0,
            ..Default::default()
        };
        assert!(quote.valid_bid())
    }

    #[test]
    fn mid_price_is_the_midpoint_of_bid_and_ask() {
        let quote = Quote {
            bid_price: 99.0,
            ask_price: 101.0,
            ..Default::default()
        };

        assert_eq!(quote.mid_price(), Some(100.0));
    }

    #[test]
    fn mid_price_falls_back_to_the_valid_side() {
        let only_bid = Quote {
            bid_price: 99.0,
            ..Default::default()
        };
        let only_ask = Quote {
            ask_price: 101.0,
            ..Default::default()
        };

        assert_eq!(only_bid.mid_price(), Some(99.0));
        assert_eq!(only_ask.mid_price(), Some(101.0));
    }

    #[test]
    fn mid_price_is_none_without_any_price() {
        assert_eq!(Quote::default().mid_price(), None);
    }

    fn create_spread_quote() -> Quote {
        Quote {
            ask_price: 10.0,
            bid_price: 9.95,
            ..Default::default()
        }
    }
}
