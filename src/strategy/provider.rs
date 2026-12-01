pub mod agent_provider;
pub mod config_provider;

use crate::asset::AssetSymbol;
use crate::error::GreedError;
use crate::strategy::runner::StrategyRunner;
use async_trait::async_trait;
use std::sync::Arc;

#[async_trait]
pub trait StrategyRunnerProvider {
    /// The runner to use for this tick. Providers may hand out the same one every time, so
    /// whatever it caches survives between ticks.
    async fn provide_strategy_runner(&self) -> Result<Arc<dyn StrategyRunner>, GreedError>;
    fn config_assets(&self) -> Vec<AssetSymbol>;
}
