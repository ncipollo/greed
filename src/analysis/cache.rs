use crate::analysis::fetcher::BarsFetcher;
use crate::analysis::result::BarsResult;
use crate::asset::AssetSymbol;
use crate::config::tactic::median::MedianPeriod;
use crate::error::GreedError;
use crate::platform::FinancialPlatform;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A symbol's historical bars and the medians rules compare prices against. The medians are
/// worked out once here because tactics read them on every tick.
#[derive(Debug, Default, PartialEq)]
pub struct BarAnalysis {
    pub bars: BarsResult,
    day_median: Option<f64>,
    week_median: Option<f64>,
    month_median: Option<f64>,
}

impl BarAnalysis {
    pub fn new(bars: BarsResult) -> Self {
        Self {
            day_median: bars.last_trading_day.average_median(),
            week_median: bars.seven_day.average_median(),
            month_median: bars.thirty_day.average_median(),
            bars,
        }
    }

    /// The median of bar averages over `period`; `None` without bars.
    pub fn median(&self, period: &MedianPeriod) -> Option<f64> {
        match period {
            MedianPeriod::Day => self.day_median,
            MedianPeriod::Week => self.week_median,
            MedianPeriod::Month => self.month_median,
        }
    }
}

struct Entry {
    fetched_at: DateTime<Utc>,
    analysis: Arc<BarAnalysis>,
}

impl Entry {
    /// The bar windows are built from the UTC date, so a new date needs new bars.
    fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        self.fetched_at.date_naive() == now.date_naive()
    }
}

/// Bar analysis per symbol, shared by every tactic that is given the same cache, so it doesn't
/// matter how long any one tactic runner lives. All users must share one platform, since entries
/// are keyed by symbol alone.
#[derive(Default)]
pub struct BarAnalysisCache {
    entries: Mutex<HashMap<AssetSymbol, Entry>>,
}

impl BarAnalysisCache {
    /// The cached analysis for `symbol`, fetched first when there is none for `now`'s UTC date.
    /// A failed fetch stores nothing, so the next call tries again.
    pub async fn analysis(
        &self,
        platform: &Arc<dyn FinancialPlatform>,
        symbol: &AssetSymbol,
        now: DateTime<Utc>,
    ) -> Result<Arc<BarAnalysis>, GreedError> {
        if let Some(analysis) = self.fresh_entry(symbol, now) {
            return Ok(analysis);
        }
        // The lock isn't held while fetching. The same `now` dates the entry and its windows.
        let bars = BarsFetcher::at(platform.clone(), now).fetch(symbol).await?;
        let analysis = Arc::new(BarAnalysis::new(bars));
        self.entries.lock().unwrap().insert(
            symbol.clone(),
            Entry {
                fetched_at: now,
                analysis: analysis.clone(),
            },
        );
        Ok(analysis)
    }

    fn fresh_entry(&self, symbol: &AssetSymbol, now: DateTime<Utc>) -> Option<Arc<BarAnalysis>> {
        self.entries
            .lock()
            .unwrap()
            .get(symbol)
            .filter(|entry| entry.is_fresh(now))
            .map(|entry| entry.analysis.clone())
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::platform::bars::Bars;
    use crate::platform::MockPlatform;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, day, hour, minute, 0).unwrap()
    }

    fn vti() -> AssetSymbol {
        AssetSymbol::new("VTI")
    }

    /// Fetches `symbol` at `now` and returns how many bar requests have been made in total.
    async fn requests_after(
        cache: &BarAnalysisCache,
        platform: &Arc<MockPlatform>,
        symbol: &str,
        now: DateTime<Utc>,
    ) -> usize {
        let dyn_platform: Arc<dyn FinancialPlatform> = platform.clone();
        cache
            .analysis(&dyn_platform, &AssetSymbol::new(symbol), now)
            .await
            .unwrap();
        platform.bar_requests().len()
    }

    #[test]
    fn stored_medians_match_the_bars() {
        let bars = BarsResult::fixture(vti());
        let analysis = BarAnalysis::new(bars.clone());

        assert_eq!(
            analysis.median(&MedianPeriod::Day),
            bars.last_trading_day.average_median()
        );
        assert_eq!(
            analysis.median(&MedianPeriod::Week),
            bars.seven_day.average_median()
        );
        assert_eq!(
            analysis.median(&MedianPeriod::Month),
            bars.thirty_day.average_median()
        );
    }

    #[test]
    fn there_is_no_median_without_bars() {
        let analysis = BarAnalysis::new(BarsResult {
            last_trading_day: Bars::default(),
            ..Default::default()
        });

        assert_eq!(analysis.median(&MedianPeriod::Day), None);
    }

    #[tokio::test]
    async fn fetches_a_symbol_once_per_utc_day() {
        let cache = BarAnalysisCache::default();
        let platform = Arc::new(MockPlatform::new());

        let first = requests_after(&cache, &platform, "VTI", at(5, 0, 1)).await;
        let same_day = requests_after(&cache, &platform, "VTI", at(5, 23, 59)).await;
        let next_day = requests_after(&cache, &platform, "VTI", at(6, 0, 1)).await;

        assert!(first > 0);
        assert_eq!(same_day, first);
        assert_eq!(next_day, first * 2);
    }

    #[tokio::test]
    async fn a_new_symbol_is_fetched_on_the_same_day() {
        let cache = BarAnalysisCache::default();
        let platform = Arc::new(MockPlatform::new());

        let first = requests_after(&cache, &platform, "VTI", at(5, 12, 0)).await;
        let second = requests_after(&cache, &platform, "SPY", at(5, 12, 1)).await;

        assert_eq!(second, first * 2);
    }

    #[tokio::test]
    async fn the_windows_are_measured_from_the_time_given() {
        let cache = BarAnalysisCache::default();
        let platform = Arc::new(MockPlatform::new());

        // Monday 2026-01-05: the last trading day is Friday 2026-01-02.
        requests_after(&cache, &platform, "VTI", at(5, 12, 0)).await;

        assert_eq!(platform.bar_requests()[0].start, at(2, 0, 0));
    }

    #[tokio::test]
    async fn a_failed_fetch_is_not_cached() {
        let cache = BarAnalysisCache::default();
        let platform: Arc<dyn FinancialPlatform> = Arc::new(
            MockPlatform::new().with_bars_results(vec![Err("bars unavailable".to_string())]),
        );

        assert!(cache
            .analysis(&platform, &vti(), at(5, 12, 0))
            .await
            .is_err());
        assert!(cache
            .analysis(&platform, &vti(), at(5, 12, 0))
            .await
            .is_ok());
    }
}
