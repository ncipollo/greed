use crate::analysis::cache::BarAnalysisCache;
use crate::asset::AssetSymbol;
use crate::clock::Timing;
use crate::config::strategy::{StrategyConfig, StrategyProperties};
use crate::config::tactic::TacticConfig;
use crate::error::GreedError;
use crate::platform::FinancialPlatform;
use crate::strategy::provider::StrategyRunnerProvider;
use crate::strategy::reader::read_tactics_from_config;
use crate::strategy::runner::{StrategyRunner, TacticStrategyRunner};
use crate::tactic::TacticRunner;
use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub struct ConfigStrategyProvider {
    loop_interval: Duration,
    platform: Arc<dyn FinancialPlatform>,
    properties: StrategyProperties,
    tactic_configs: Vec<TacticConfig>,
    timing: Timing,
    bar_cache: Arc<BarAnalysisCache>,
}

impl ConfigStrategyProvider {
    /// Wires the runners it provides to `timing` instead of the live clock and pacer.
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// Gives the runners it builds a cache shared with other tactics.
    pub fn with_bar_cache(mut self, bar_cache: Arc<BarAnalysisCache>) -> Self {
        self.bar_cache = bar_cache;
        self
    }

    pub async fn new(
        config_path: PathBuf,
        loop_interval: Duration,
        platform: Arc<dyn FinancialPlatform>,
        strategy_config: StrategyConfig,
    ) -> Result<Self, GreedError> {
        let tactic_configs = read_tactics_from_config(&config_path, &strategy_config).await?;
        Ok(Self::from_tactics(
            loop_interval,
            platform,
            strategy_config.properties(),
            tactic_configs,
        ))
    }

    /// A provider for tactics already in hand, like the top-level tactics of a config.
    pub fn from_tactics(
        loop_interval: Duration,
        platform: Arc<dyn FinancialPlatform>,
        properties: StrategyProperties,
        tactic_configs: Vec<TacticConfig>,
    ) -> Self {
        Self {
            loop_interval,
            platform,
            properties,
            tactic_configs,
            timing: Timing::default(),
            bar_cache: Default::default(),
        }
    }
}

#[async_trait]
impl StrategyRunnerProvider for ConfigStrategyProvider {
    async fn provide_strategy_runner(&self) -> Result<Box<dyn StrategyRunner>, GreedError> {
        let tactic_runners = self
            .tactic_configs
            .iter()
            .map(|tactic_config| {
                TacticRunner::with_clock(
                    tactic_config.clone(),
                    self.platform.clone(),
                    self.properties.clone(),
                    self.timing.clock.clone(),
                    self.bar_cache.clone(),
                )
            })
            .collect();
        let strategy_runner = TacticStrategyRunner::with_pacer(
            self.loop_interval,
            self.properties.clone(),
            tactic_runners,
            self.timing.pacer.clone(),
        );
        Ok(Box::new(strategy_runner))
    }

    fn config_assets(&self) -> Vec<AssetSymbol> {
        self.tactic_configs
            .iter()
            .flat_map(|tactic_config| tactic_config.assets())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use crate::platform::noop::NoOpPlatform;

    #[tokio::test]
    async fn provide_strategy_runner_no_tactics() {
        let provider = provider_for_config("config_minimal.toml").await;
        let runner = provider
            .provide_strategy_runner()
            .await
            .expect("should return runner");
        let strategy_runner = runner
            .as_any()
            .downcast_ref::<TacticStrategyRunner>()
            .expect("should be TacticStrategyRunner");
        assert_eq!(strategy_runner.tactic_runner_count(), 0);
    }

    #[tokio::test]
    async fn provide_strategy_runner_with_tactics() {
        let provider = provider_for_config("config_multi_tactic.toml").await;
        let runner = provider
            .provide_strategy_runner()
            .await
            .expect("should return runner");
        let strategy_runner = runner
            .as_any()
            .downcast_ref::<TacticStrategyRunner>()
            .expect("should be TacticStrategyRunner");
        assert_ne!(strategy_runner.tactic_runner_count(), 0);
    }

    #[tokio::test]
    async fn config_assets() {
        let provider = provider_for_config("config_multi_tactic.toml").await;
        let assets = provider.config_assets();
        assert_eq!(assets.len(), 2);
        assert!(assets.contains(&AssetSymbol::new("VTI")));
        assert!(assets.contains(&AssetSymbol::new("UVXY")));
    }

    #[tokio::test]
    async fn from_tactics_provides_given_tactics() {
        let tactics = fixture::config("config_single_tactic.toml").await.tactics;
        let provider = ConfigStrategyProvider::from_tactics(
            Duration::from_secs(1),
            NoOpPlatform::arc(),
            Default::default(),
            tactics,
        );
        let runner = provider
            .provide_strategy_runner()
            .await
            .expect("should return runner");
        let strategy_runner = runner
            .as_any()
            .downcast_ref::<TacticStrategyRunner>()
            .expect("should be TacticStrategyRunner");
        assert_eq!(strategy_runner.tactic_runner_count(), 1);
        assert_eq!(provider.config_assets(), vec![AssetSymbol::new("VTI")]);
    }

    async fn provider_for_config(config_name: &str) -> ConfigStrategyProvider {
        let strategy_config = StrategyConfig::LocalFile {
            path: config_name.to_string(),
            properties: Default::default(),
        };
        ConfigStrategyProvider::new(
            fixture::path(config_name),
            Duration::from_secs(1),
            NoOpPlatform::arc(),
            strategy_config,
        )
        .await
        .expect("should create provider")
    }
}
