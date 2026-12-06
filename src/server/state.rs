use crate::config::platform::PlatformType;
use crate::jobs::JobQueue;
use crate::platform::FinancialPlatform;
use std::path::PathBuf;
use std::sync::Arc;

/// Shared state for HTTP handlers.
pub struct AppState {
    pub platform_type: PlatformType,
    pub is_simulated: bool,
    pub platform: Arc<dyn FinancialPlatform>,
    pub db_path: PathBuf,
    /// Runs backfill and backtest jobs one at a time and remembers their results.
    pub jobs: JobQueue,
    /// The config file this server was started with, if known. Strategy files named by a config
    /// sent in a request body resolve relative to its directory.
    pub config_path: Option<PathBuf>,
}

impl AppState {
    pub fn new(
        platform_type: PlatformType,
        is_simulated: bool,
        platform: Arc<dyn FinancialPlatform>,
        db_path: PathBuf,
    ) -> Self {
        Self {
            platform_type,
            is_simulated,
            platform,
            db_path,
            jobs: JobQueue::default(),
            config_path: None,
        }
    }

    pub fn with_config_path(mut self, config_path: PathBuf) -> Self {
        self.config_path = Some(config_path);
        self
    }
}

#[cfg(test)]
mod test {
    use crate::config::platform::PlatformType;
    use crate::platform::noop::NoOpPlatform;
    use crate::server::state::AppState;
    use std::path::PathBuf;

    #[tokio::test]
    async fn new_sets_fields() {
        let db_path = PathBuf::from("unused.duckdb");
        let state = AppState::new(
            PlatformType::Alpaca,
            true,
            NoOpPlatform::arc(),
            db_path.clone(),
        );
        assert_eq!(state.platform_type, PlatformType::Alpaca);
        assert!(state.is_simulated);
        assert_eq!(state.db_path, db_path);
        assert!(state.platform.account().await.is_ok());
    }
}
