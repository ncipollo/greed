use crate::asset::AssetSymbol;
use crate::clock::Pacer;
use crate::config::strategy::StrategyProperties;
use crate::tactic::TacticRunner;
use async_trait::async_trait;
use log::{info, warn};
#[cfg(test)]
use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

#[async_trait(?Send)]
pub trait StrategyRunner {
    async fn run(&self, config_assets: &[AssetSymbol]);
    #[cfg(test)]
    fn as_any(&self) -> &dyn Any;
}

pub struct TacticStrategyRunner {
    loop_interval: Duration,
    strategy_properties: StrategyProperties,
    tactic_runners: Vec<TacticRunner>,
    pacer: Arc<dyn Pacer>,
}

impl TacticStrategyRunner {
    pub fn with_pacer(
        loop_interval: Duration,
        strategy_properties: StrategyProperties,
        tactic_runners: Vec<TacticRunner>,
        pacer: Arc<dyn Pacer>,
    ) -> Self {
        Self {
            loop_interval,
            strategy_properties,
            tactic_runners,
            pacer,
        }
    }

    #[cfg(test)]
    pub fn tactic_runner_count(&self) -> usize {
        self.tactic_runners.len()
    }

    #[cfg(test)]
    pub fn loop_interval(&self) -> Duration {
        self.loop_interval
    }
}

#[async_trait(?Send)]
impl StrategyRunner for TacticStrategyRunner {
    async fn run(&self, config_assets: &[AssetSymbol]) {
        let name = self.strategy_properties.name.clone();
        if !name.is_empty() {
            info!("🚀 running strategy: {}", self.strategy_properties.name);
        }
        for tactic_runner in &self.tactic_runners {
            let _ = tactic_runner
                .run(config_assets)
                .await
                .inspect_err(|e| warn!("{e}"));
            self.pacer.pause(self.loop_interval).await;
        }
    }

    #[cfg(test)]
    fn as_any(&self) -> &dyn Any {
        self
    }
}
