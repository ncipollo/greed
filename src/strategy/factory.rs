use crate::analysis::cache::BarAnalysisCache;
use crate::clock::Timing;
use crate::config::strategy::{StrategyConfig, StrategyProperties};
use crate::config::Config;
use crate::error::GreedError;
use crate::platform::FinancialPlatform;
use crate::strategy::provider::config_provider::ConfigStrategyProvider;
use crate::strategy::provider::StrategyRunnerProvider;
use crate::strategy::reload::ReloadPolicy;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub struct StrategyProviderFactory<'a> {
    config: &'a Config,
    config_path: PathBuf,
    platform: &'a Arc<dyn FinancialPlatform>,
    timing: Timing,
    bar_cache: Arc<BarAnalysisCache>,
    reload_policy: ReloadPolicy,
}

impl<'a> StrategyProviderFactory<'a> {
    pub fn new(
        config: &'a Config,
        config_path: PathBuf,
        platform: &'a Arc<dyn FinancialPlatform>,
    ) -> StrategyProviderFactory<'a> {
        Self {
            config,
            config_path,
            platform,
            timing: Timing::default(),
            bar_cache: Default::default(),
            reload_policy: ReloadPolicy::OnChange {
                toml: config.reload_on_change,
            },
        }
    }

    /// Wires the strategies it creates to `timing` instead of the live clock and pacer.
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// Has every config strategy it creates share `bar_cache`.
    pub fn with_bar_cache(mut self, bar_cache: Arc<BarAnalysisCache>) -> Self {
        self.bar_cache = bar_cache;
        self
    }

    /// Keeps every strategy it creates on the files as first read.
    pub fn without_reload(mut self) -> Self {
        self.reload_policy = ReloadPolicy::Never;
        self
    }

    pub async fn create_providers(
        &self,
    ) -> Result<Vec<Box<dyn StrategyRunnerProvider>>, GreedError> {
        let strategy_configs = self.config.strategies.clone();
        let mut providers = Vec::new();
        for strategy_config in strategy_configs {
            let provider = self.provider_for_strategy_config(strategy_config).await?;
            providers.push(provider);
        }
        // Top-level tactics run last, as a nameless strategy that takes the whole portfolio.
        if !self.config.tactics.is_empty() {
            let provider = ConfigStrategyProvider::from_tactics(
                self.loop_interval(),
                self.platform.clone(),
                StrategyProperties::default(),
                self.config.tactics.clone(),
            )
            .with_timing(self.timing.clone())
            .with_bar_cache(self.bar_cache.clone());
            providers.push(Box::new(provider));
        }
        Ok(providers)
    }

    fn loop_interval(&self) -> Duration {
        Duration::from_secs(self.config.interval)
    }

    async fn provider_for_strategy_config(
        &self,
        strategy_config: StrategyConfig,
    ) -> Result<Box<dyn StrategyRunnerProvider>, GreedError> {
        let provider = ConfigStrategyProvider::new(
            self.config_path.clone(),
            self.loop_interval(),
            self.platform.clone(),
            strategy_config,
            self.reload_policy,
        )
        .await?
        .with_timing(self.timing.clone())
        .with_bar_cache(self.bar_cache.clone());
        Ok(Box::new(provider))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset::AssetSymbol;
    use crate::fixture;
    use crate::platform::noop::NoOpPlatform;
    use crate::strategy::runner::TacticStrategyRunner;

    async fn providers_for(config_name: &str) -> Vec<Box<dyn StrategyRunnerProvider>> {
        let config = fixture::config(config_name).await;
        let platform = NoOpPlatform::arc();
        StrategyProviderFactory::new(&config, fixture::path(config_name), &platform)
            .create_providers()
            .await
            .expect("should create providers")
    }

    #[tokio::test]
    async fn no_strategies_or_tactics_creates_no_providers() {
        assert!(providers_for("config_minimal.toml").await.is_empty());
    }

    #[tokio::test]
    async fn top_level_tactics_get_their_own_provider() {
        let providers = providers_for("config_single_tactic.toml").await;
        assert_eq!(providers.len(), 1);
        let runner = providers[0].provide_strategy_runner().await.unwrap();
        let runner = runner
            .as_any()
            .downcast_ref::<TacticStrategyRunner>()
            .expect("should be TacticStrategyRunner");
        assert_eq!(runner.tactic_runner_count(), 1);
        assert_eq!(runner.loop_interval(), Duration::from_secs(300));
    }

    #[tokio::test]
    async fn top_level_tactics_come_after_strategies() {
        let providers = providers_for("config_strategic.toml").await;
        assert_eq!(providers.len(), 4);
        assert_eq!(providers[3].config_assets(), vec![AssetSymbol::new("SPY")]);
    }
}
