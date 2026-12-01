use crate::analysis::cache::BarAnalysisCache;
use crate::clock::Timing;
use crate::config::strategy::StrategyConfig;
use crate::config::Config;
use crate::error::GreedError;
use crate::platform::FinancialPlatform;
use crate::strategy::provider::agent_provider::AgentStrategyProvider;
use crate::strategy::provider::config_provider::ConfigStrategyProvider;
use crate::strategy::provider::StrategyRunnerProvider;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub struct StrategyProviderFactory<'a> {
    config: &'a Config,
    config_path: PathBuf,
    platform: &'a Arc<dyn FinancialPlatform>,
    timing: Timing,
    bar_cache: Arc<BarAnalysisCache>,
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

    pub async fn create_providers(
        &self,
    ) -> Result<Vec<Box<dyn StrategyRunnerProvider>>, GreedError> {
        let strategy_configs = self.config.strategies.clone();
        let mut providers = Vec::new();
        for strategy_config in strategy_configs {
            let provider = self.provider_for_strategy_config(strategy_config).await?;
            providers.push(provider);
        }
        Ok(providers)
    }

    async fn provider_for_strategy_config(
        &self,
        strategy_config: StrategyConfig,
    ) -> Result<Box<dyn StrategyRunnerProvider>, GreedError> {
        match strategy_config {
            StrategyConfig::Agent { .. } => {
                let provider = AgentStrategyProvider::new(
                    self.config_path.clone(),
                    Duration::from_secs(self.config.interval),
                    strategy_config,
                    self.platform.clone(),
                )
                .await?;
                Ok(Box::new(provider))
            }
            StrategyConfig::LocalFile { .. } => {
                let provider = ConfigStrategyProvider::new(
                    self.config_path.clone(),
                    Duration::from_secs(self.config.interval),
                    self.platform.clone(),
                    strategy_config,
                )
                .await?
                .with_timing(self.timing.clone())
                .with_bar_cache(self.bar_cache.clone());
                Ok(Box::new(provider))
            }
        }
    }
}
