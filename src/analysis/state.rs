use crate::analysis::result::BarsResult;
use crate::asset::AssetSymbol;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default, PartialEq)]
pub struct AnalysisState {
    pub bars_by_symbol: Arc<HashMap<AssetSymbol, BarsResult>>,
    last_fetch_time: DateTime<Utc>,
}

impl AnalysisState {
    pub fn new(
        bars_by_symbol: HashMap<AssetSymbol, BarsResult>,
        last_fetch_time: DateTime<Utc>,
    ) -> Self {
        Self {
            bars_by_symbol: Arc::new(bars_by_symbol),
            last_fetch_time,
        }
    }
    /// True once `now` is on a different UTC date than the last fetch. UTC because the bar
    /// windows (`FetcherTimeRanges`) are built from the UTC date.
    pub fn should_fetch(&self, now: DateTime<Utc>) -> bool {
        let now_date = now.date_naive();
        let last_fetch_date = self.last_fetch_time.date_naive();

        now_date != last_fetch_date
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, day, hour, minute, 0).unwrap()
    }

    #[test]
    fn should_fetch_before_anything_was_fetched() {
        assert!(AnalysisState::default().should_fetch(at(5, 12, 0)))
    }

    #[test]
    fn should_not_fetch_again_within_a_utc_day() {
        let state = AnalysisState::new(HashMap::new(), at(5, 0, 1));

        assert!(!state.should_fetch(at(5, 23, 59)))
    }

    #[test]
    fn should_fetch_after_utc_midnight() {
        let state = AnalysisState::new(HashMap::new(), at(5, 23, 59));

        assert!(state.should_fetch(at(6, 0, 1)))
    }
}
