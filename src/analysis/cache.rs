use crate::analysis::fetcher::BarsFetcher;
use crate::analysis::result::BarsResult;
use crate::asset::AssetSymbol;
use crate::config::tactic::median::MedianPeriod;
use crate::error::GreedError;
use crate::platform::FinancialPlatform;
use chrono::{DateTime, Duration, NaiveDate, Timelike, Utc};
use log::warn;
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

/// Cached bars go stale at 00:00, 06:00, 12:00 and 18:00 UTC.
const REFRESH_PERIOD_HOURS: u32 = 6;

/// How long to keep using earlier bars after a failed refresh before trying again, so an outage
/// doesn't cause a request on every tick.
const REFRESH_RETRY_MINUTES: i64 = 5;

/// The UTC date and the period within it. The date is part of it so that a new day is always a
/// new period.
fn refresh_period(time: DateTime<Utc>) -> (NaiveDate, u32) {
    (time.date_naive(), time.hour() / REFRESH_PERIOD_HOURS)
}

#[derive(Clone)]
struct Entry {
    fetched_at: DateTime<Utc>,
    analysis: Arc<BarAnalysis>,
    /// Set when a refresh fails.
    retry_at: Option<DateTime<Utc>>,
}

impl Entry {
    /// Whether to use this entry at `now` without fetching.
    fn is_usable(&self, now: DateTime<Utc>) -> bool {
        refresh_period(self.fetched_at) == refresh_period(now)
            || (self.has_windows_for(now) && self.retry_at.is_some_and(|retry_at| now < retry_at))
    }

    /// The bar windows are built from the UTC date, so only an entry from `now`'s date covers
    /// the right ones.
    fn has_windows_for(&self, now: DateTime<Utc>) -> bool {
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
    /// The cached analysis for `symbol`, fetched on the first use in each six hour UTC period.
    ///
    /// If a refresh fails, earlier bars from the same UTC date are returned and the fetch is
    /// retried after a delay. With nothing from that date the error is returned, and the next
    /// call tries again.
    pub async fn analysis(
        &self,
        platform: &Arc<dyn FinancialPlatform>,
        symbol: &AssetSymbol,
        now: DateTime<Utc>,
    ) -> Result<Arc<BarAnalysis>, GreedError> {
        let cached = self.entries.lock().unwrap().get(symbol).cloned();
        if let Some(entry) = cached.as_ref().filter(|entry| entry.is_usable(now)) {
            return Ok(entry.analysis.clone());
        }
        // The lock isn't held while fetching. The same `now` dates the entry and its windows.
        match BarsFetcher::at(platform.clone(), now).fetch(symbol).await {
            Ok(bars) => {
                let analysis = Arc::new(BarAnalysis::new(bars));
                self.store(
                    symbol,
                    Entry {
                        fetched_at: now,
                        analysis: analysis.clone(),
                        retry_at: None,
                    },
                );
                Ok(analysis)
            }
            Err(error) => {
                let Some(mut entry) = cached.filter(|entry| entry.has_windows_for(now)) else {
                    return Err(error);
                };
                warn!(
                    "failed to refresh bars for {}, using the ones fetched at {}: {error}",
                    symbol.symbol, entry.fetched_at
                );
                entry.retry_at = Some(now + Duration::minutes(REFRESH_RETRY_MINUTES));
                let analysis = entry.analysis.clone();
                self.store(symbol, entry);
                Ok(analysis)
            }
        }
    }

    fn store(&self, symbol: &AssetSymbol, entry: Entry) {
        self.entries.lock().unwrap().insert(symbol.clone(), entry);
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::platform::bar::Bar;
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
    async fn fetches_a_symbol_once_within_a_period() {
        let cache = BarAnalysisCache::default();
        let platform = Arc::new(MockPlatform::new());

        let first = requests_after(&cache, &platform, "VTI", at(5, 6, 0)).await;
        let later = requests_after(&cache, &platform, "VTI", at(5, 11, 59)).await;

        assert_eq!(first, 4);
        assert_eq!(later, 4);
    }

    #[tokio::test]
    async fn refetches_at_each_period_boundary() {
        let cache = BarAnalysisCache::default();
        let platform = Arc::new(MockPlatform::new());
        let mut totals = Vec::new();

        // Each pair is the end of one period and the start of the next, ending past midnight.
        for time in [
            at(5, 5, 59),
            at(5, 6, 0),
            at(5, 11, 59),
            at(5, 12, 0),
            at(5, 17, 59),
            at(5, 18, 0),
            at(5, 23, 59),
            at(6, 0, 0),
        ] {
            totals.push(requests_after(&cache, &platform, "VTI", time).await);
        }

        assert_eq!(totals, [4, 8, 8, 12, 12, 16, 16, 20]);
    }

    #[tokio::test]
    async fn the_same_period_on_another_day_is_stale() {
        let cache = BarAnalysisCache::default();
        let platform = Arc::new(MockPlatform::new());

        requests_after(&cache, &platform, "VTI", at(5, 12, 0)).await;
        let next_day = requests_after(&cache, &platform, "VTI", at(6, 12, 0)).await;

        assert_eq!(next_day, 8);
    }

    /// One fetch's worth of results, every window holding a single bar at `price`.
    fn fetch_at_price(price: f64) -> Vec<Result<Bars, String>> {
        vec![Ok(Bars::with_bars(vec![Bar::fixture(price)])); 4]
    }

    fn median_of(price: f64) -> Option<f64> {
        Bars::with_bars(vec![Bar::fixture(price)]).average_median()
    }

    #[tokio::test]
    async fn a_refresh_updates_the_medians() {
        let cache = BarAnalysisCache::default();
        let results = [fetch_at_price(100.0), fetch_at_price(200.0)].concat();
        let platform: Arc<dyn FinancialPlatform> =
            Arc::new(MockPlatform::new().with_bars_results(results));

        let before = cache
            .analysis(&platform, &vti(), at(5, 5, 0))
            .await
            .unwrap();
        let after = cache
            .analysis(&platform, &vti(), at(5, 6, 0))
            .await
            .unwrap();

        assert_eq!(before.median(&MedianPeriod::Day), median_of(100.0));
        assert_eq!(after.median(&MedianPeriod::Day), median_of(200.0));
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_same_days_bars_and_waits_to_retry() {
        let cache = BarAnalysisCache::default();
        let mut results = fetch_at_price(100.0);
        results.push(Err("outage".to_string()));
        results.extend(fetch_at_price(200.0));
        let mock = Arc::new(MockPlatform::new().with_bars_results(results));
        let platform: Arc<dyn FinancialPlatform> = mock.clone();
        let mut seen = Vec::new();

        // Fetch, failed refresh, still waiting, then the retry.
        for time in [at(5, 5, 0), at(5, 6, 0), at(5, 6, 4), at(5, 6, 5)] {
            let analysis = cache.analysis(&platform, &vti(), time).await.unwrap();
            seen.push((
                analysis.median(&MedianPeriod::Day),
                mock.bar_requests().len(),
            ));
        }

        let old = median_of(100.0);
        assert_eq!(seen, [(old, 4), (old, 5), (old, 5), (median_of(200.0), 9)]);
    }

    #[tokio::test]
    async fn a_failed_refresh_never_uses_the_previous_days_bars() {
        let cache = BarAnalysisCache::default();
        let mut results = fetch_at_price(100.0);
        results.push(Err("outage".to_string()));
        let platform: Arc<dyn FinancialPlatform> =
            Arc::new(MockPlatform::new().with_bars_results(results));

        cache
            .analysis(&platform, &vti(), at(5, 23, 59))
            .await
            .unwrap();

        assert!(cache
            .analysis(&platform, &vti(), at(6, 0, 0))
            .await
            .is_err());
        // The next call retries right away.
        assert!(cache.analysis(&platform, &vti(), at(6, 0, 0)).await.is_ok());
    }

    #[tokio::test]
    async fn the_retry_delay_does_not_carry_old_bars_past_midnight() {
        let cache = BarAnalysisCache::default();
        let mut results = fetch_at_price(100.0);
        results.push(Err("outage".to_string()));
        results.push(Err("outage".to_string()));
        let platform: Arc<dyn FinancialPlatform> =
            Arc::new(MockPlatform::new().with_bars_results(results));

        cache
            .analysis(&platform, &vti(), at(5, 12, 0))
            .await
            .unwrap();
        cache
            .analysis(&platform, &vti(), at(5, 23, 58))
            .await
            .unwrap();

        assert!(cache
            .analysis(&platform, &vti(), at(6, 0, 1))
            .await
            .is_err());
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
