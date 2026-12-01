use crate::analysis::cache::{BarAnalysis, BarAnalysisCache};
use crate::asset::AssetSymbol;
use crate::clock::{Clock, SystemClock};
use crate::error::GreedError;
use crate::platform::FinancialPlatform;
use std::collections::HashMap;
use std::sync::Arc;

pub mod cache;
pub mod fetcher;
pub mod result;
pub(crate) mod time_range;

/// Each analyzed symbol's bars, shared with the cache they came from.
pub type AnalysisBySymbol = Arc<HashMap<AssetSymbol, Arc<BarAnalysis>>>;

pub struct AssetAnalyzer {
    cache: Arc<BarAnalysisCache>,
    platform: Arc<dyn FinancialPlatform>,
    clock: Arc<dyn Clock>,
}

impl AssetAnalyzer {
    /// An analyzer with its own empty cache on the live clock, so it always fetches fresh bars.
    pub fn new(platform: Arc<dyn FinancialPlatform>) -> Self {
        Self::with_cache(platform, Arc::new(SystemClock), Default::default())
    }

    /// Bars come from `cache`, which refetches them once per UTC day as seen by `clock`.
    pub fn with_cache(
        platform: Arc<dyn FinancialPlatform>,
        clock: Arc<dyn Clock>,
        cache: Arc<BarAnalysisCache>,
    ) -> Self {
        Self {
            cache,
            platform,
            clock,
        }
    }

    /// The analysis of every asset, or an error if any of them can't be fetched. Assets that
    /// were fetched stay cached.
    pub async fn analyze_bars(
        &self,
        assets: &[AssetSymbol],
    ) -> Result<AnalysisBySymbol, GreedError> {
        let now = self.clock.now();
        let mut analysis_by_symbol = HashMap::new();
        for symbol in assets {
            let analysis = self.cache.analysis(&self.platform, symbol, now).await?;
            analysis_by_symbol.insert(symbol.clone(), analysis);
        }
        Ok(Arc::new(analysis_by_symbol))
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::clock::SimulatedClock;
    use crate::platform::bars::Bars;
    use crate::platform::MockPlatform;
    use chrono::{TimeZone, Utc};

    #[tokio::test]
    async fn a_retry_only_fetches_the_symbols_that_failed() {
        let bars = || Ok(Bars::default());
        // VTI's four requests succeed, then SPY's first one fails.
        let platform = Arc::new(MockPlatform::new().with_bars_results(vec![
            bars(),
            bars(),
            bars(),
            bars(),
            Err("bars unavailable".to_string()),
        ]));
        let clock = Arc::new(SimulatedClock::new(
            Utc.with_ymd_and_hms(2026, 1, 5, 12, 0, 0).unwrap(),
        ));
        let analyzer = AssetAnalyzer::with_cache(platform.clone(), clock, Default::default());
        let assets = [AssetSymbol::new("VTI"), AssetSymbol::new("SPY")];

        assert!(analyzer.analyze_bars(&assets).await.is_err());
        let analysis = analyzer.analyze_bars(&assets).await.unwrap();

        assert_eq!(analysis.len(), 2);
        let requested: Vec<String> = platform
            .bar_requests()
            .iter()
            .map(|r| r.symbol.symbol.clone())
            .collect();
        assert_eq!(requested.iter().filter(|s| *s == "VTI").count(), 4);
        assert_eq!(requested.iter().filter(|s| *s == "SPY").count(), 5);
    }
}
