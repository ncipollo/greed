use crate::analysis::cache::BarAnalysisCache;
use crate::asset::AssetSymbol;
use crate::clock::Timing;
use crate::config::strategy::{StrategyConfig, StrategyProperties};
use crate::config::tactic::TacticConfig;
use crate::error::GreedError;
use crate::platform::FinancialPlatform;
use crate::strategy::path::path_for_config;
use crate::strategy::provider::StrategyRunnerProvider;
use crate::strategy::reader::{read_config_from_path, read_tactics_from_config};
use crate::strategy::reload::{log_symbol_changes, FileWatch, ReloadPolicy};
use crate::strategy::runner::{StrategyRunner, TacticStrategyRunner};
use crate::tactic::TacticRunner;
use async_trait::async_trait;
use log::{info, warn};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::Mutex;

pub struct ConfigStrategyProvider {
    loop_interval: Duration,
    platform: Arc<dyn FinancialPlatform>,
    properties: StrategyProperties,
    tactic_configs: RwLock<Vec<TacticConfig>>,
    /// The strategy file, if it is to be reloaded when it changes.
    watch: Option<Mutex<FileWatch>>,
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
        reload_policy: ReloadPolicy,
    ) -> Result<Self, GreedError> {
        let path = path_for_config(&config_path, &strategy_config)?;
        let watch = reload_policy
            .watches(&path)
            .then(|| Mutex::new(FileWatch::new(path)));
        let tactic_configs = read_tactics_from_config(&config_path, &strategy_config).await?;
        let provider = Self::from_tactics(
            loop_interval,
            platform,
            strategy_config.properties(),
            tactic_configs,
        );
        Ok(Self { watch, ..provider })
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
            tactic_configs: RwLock::new(tactic_configs),
            watch: None,
            timing: Timing::default(),
            bar_cache: Default::default(),
        }
    }

    /// Swaps in the strategy file's tactics if it changed. A file that can't be read leaves the
    /// last good tactics in place until it changes again.
    async fn reload_if_changed(&self) {
        let Some(watch) = &self.watch else {
            return;
        };
        let mut watch = watch.lock().await;
        if !watch.changed() {
            return;
        }
        let path = watch.path();
        match read_config_from_path(path).await {
            Ok(config) => {
                info!("♻️ reloaded {}", path.display());
                let before = self.config_assets();
                *self.tactic_configs.write().unwrap() = config.tactics;
                log_symbol_changes(&before, &self.config_assets());
            }
            Err(e) => warn!(
                "failed to reload {}, keeping the last good version: {e}",
                path.display()
            ),
        }
    }
}

#[async_trait]
impl StrategyRunnerProvider for ConfigStrategyProvider {
    async fn provide_strategy_runner(&self) -> Result<Box<dyn StrategyRunner>, GreedError> {
        self.reload_if_changed().await;
        let tactic_runners = self
            .tactic_configs
            .read()
            .unwrap()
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
            .read()
            .unwrap()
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
    use itertools::Itertools;
    use uuid::Uuid;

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
            ReloadPolicy::Never,
        )
        .await
        .expect("should create provider")
    }

    #[tokio::test]
    async fn reloads_a_changed_toml_file_when_opted_in() {
        let file = StrategyFile::new("toml", &toml_tactic("VTI"));
        let provider = file.provider(ReloadPolicy::OnChange { toml: true }).await;

        file.write(&toml_tactic("BRK.B"));

        assert_eq!(provided_assets(&provider).await, symbols(&["BRK.B"]));
    }

    #[tokio::test]
    async fn leaves_a_toml_file_alone_without_opting_in() {
        let file = StrategyFile::new("toml", &toml_tactic("VTI"));
        let provider = file.provider(ReloadPolicy::OnChange { toml: false }).await;

        file.write(&toml_tactic("BRK.B"));

        assert_eq!(provided_assets(&provider).await, symbols(&["VTI"]));
    }

    #[tokio::test]
    async fn reloads_a_changed_csv_file_without_opting_in() {
        let header = "asset,amount,buy,sell,skip\n";
        let file = StrategyFile::new("csv", &format!("{header}VTI,50,5,1,false\n"));
        let provider = file.provider(ReloadPolicy::OnChange { toml: false }).await;

        file.write(&format!("{header}BRK.B,50,5,1,false\n"));

        assert_eq!(provided_assets(&provider).await, symbols(&["BRK.B"]));
    }

    #[tokio::test]
    async fn an_emptied_file_leaves_no_tactics() {
        for extension in ["toml", "csv"] {
            let contents = match extension {
                "toml" => toml_tactic("VTI"),
                _ => "asset,amount,buy,sell,skip\nVTI,50,5,1,false\n".to_string(),
            };
            let file = StrategyFile::new(extension, &contents);
            let provider = file.provider(ReloadPolicy::OnChange { toml: true }).await;

            file.write("");

            assert_eq!(provided_assets(&provider).await, symbols(&[]));
        }
    }

    #[tokio::test]
    async fn a_broken_or_missing_file_keeps_the_last_good_tactics() {
        let file = StrategyFile::new("toml", &toml_tactic("VTI"));
        let provider = file.provider(ReloadPolicy::OnChange { toml: true }).await;

        file.write("[[tactics");
        assert_eq!(provided_assets(&provider).await, symbols(&["VTI"]));

        std::fs::remove_file(&file.0).unwrap();
        assert_eq!(provided_assets(&provider).await, symbols(&["VTI"]));

        file.write(&toml_tactic("BRK.B"));
        assert_eq!(provided_assets(&provider).await, symbols(&["BRK.B"]));
    }

    struct StrategyFile(PathBuf);

    impl StrategyFile {
        fn new(extension: &str, contents: &str) -> Self {
            let name = format!("greed_strategy_{}.{extension}", Uuid::new_v4());
            let file = Self(std::env::temp_dir().join(name));
            file.write(contents);
            file
        }

        fn write(&self, contents: &str) {
            std::fs::write(&self.0, contents).unwrap();
        }

        async fn provider(&self, reload_policy: ReloadPolicy) -> ConfigStrategyProvider {
            let strategy_config = StrategyConfig::LocalFile {
                path: self.0.display().to_string(),
                properties: Default::default(),
            };
            ConfigStrategyProvider::new(
                self.0.clone(),
                Duration::from_secs(1),
                NoOpPlatform::arc(),
                strategy_config,
                reload_policy,
            )
            .await
            .expect("should create provider")
        }
    }

    impl Drop for StrategyFile {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    fn toml_tactic(symbol: &str) -> String {
        format!(
            "[[tactics]]\nname = \"t\"\n[tactics.buy]\nfor = {{ stock = \"{symbol}\" }}\nwhen = {{ below_median_percent = 5.0 }}\ndo = {{ buy_percent = 10.0 }}\n"
        )
    }

    async fn provided_assets(provider: &ConfigStrategyProvider) -> Vec<AssetSymbol> {
        provider.provide_strategy_runner().await.unwrap();
        provider.config_assets().into_iter().unique().collect()
    }

    fn symbols(names: &[&str]) -> Vec<AssetSymbol> {
        names.iter().map(|name| AssetSymbol::new(name)).collect()
    }
}
