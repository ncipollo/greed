//! Pieces shared by the endpoints that queue a job from a JSON body.

use crate::asset::AssetSymbol;
use crate::backfill::target_from_parsed_config;
use crate::config::platform::PlatformType;
use crate::config::Config;
use crate::jobs::JobId;
use crate::server::error::ApiError;
use crate::server::state::AppState;
use serde::de::DeserializeOwned;
use serde::Serialize;

/// Parses a JSON request body. Taking the raw bytes (rather than axum's `Json` extractor) keeps
/// every failure in the standard `{ "message": "..." }` shape instead of axum's plain text.
pub(crate) fn parse_json_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request(format!("invalid request body: {e}")))
}

/// Every symbol the config trades, plus the platform it names.
///
/// A config sent over HTTP has no file location, so the strategy files it points at are read
/// relative to the config this server was started with.
pub(crate) async fn config_symbols(
    state: &AppState,
    config: &Config,
) -> Result<(PlatformType, Vec<AssetSymbol>), ApiError> {
    if !config.strategies.is_empty() && state.config_path.is_none() {
        return Err(ApiError::bad_request(
            "the config names strategy files, but this server has no config directory to find them in",
        ));
    }
    let config_path = state.config_path.clone().unwrap_or_default();
    let target = target_from_parsed_config(config, &config_path)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if target.symbols.is_empty() {
        return Err(ApiError::bad_request("the config trades no symbols"));
    }
    Ok((target.platform, target.symbols))
}

/// Where to poll a queued job.
#[derive(Debug, PartialEq, Serialize)]
pub struct JobLink {
    pub job_id: JobId,
    /// Path of the status endpoint, e.g. `/jobs/<job_id>`.
    pub status: String,
}

impl JobLink {
    pub fn new(job_id: JobId) -> Self {
        Self {
            job_id,
            status: format!("/jobs/{job_id}"),
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::fixture;
    use crate::platform::noop::NoOpPlatform;
    use std::path::PathBuf;

    fn state() -> AppState {
        AppState::new(
            PlatformType::Alpaca,
            false,
            NoOpPlatform::arc(),
            PathBuf::from("unused.duckdb"),
        )
    }

    #[test]
    fn a_malformed_body_is_a_bad_request() {
        let result = parse_json_body::<Config>(b"{ nope");

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn symbols_come_from_the_configs_own_tactics() {
        let config = fixture::config("config_multi_tactic.toml").await;

        let (platform, symbols) = config_symbols(&state(), &config).await.unwrap();

        assert_eq!(platform, PlatformType::Alpaca);
        assert_eq!(
            symbols,
            vec![AssetSymbol::new("VTI"), AssetSymbol::new("UVXY")]
        );
    }

    #[tokio::test]
    async fn strategy_files_resolve_against_the_servers_config_directory() {
        let config = fixture::config("config_strategic.toml").await;
        let with_dir = state().with_config_path(fixture::path("config_strategic.toml"));

        let (_, symbols) = config_symbols(&with_dir, &config).await.unwrap();

        assert!(symbols.contains(&AssetSymbol::new("SPY")));
        assert!(config_symbols(&state(), &config).await.is_err());
    }

    #[tokio::test]
    async fn a_config_with_no_symbols_is_rejected() {
        let config = fixture::config("config_minimal.toml").await;

        assert!(config_symbols(&state(), &config).await.is_err());
    }

    #[test]
    fn the_link_points_at_the_status_endpoint() {
        let id = JobId::new();

        assert_eq!(JobLink::new(id).status, format!("/jobs/{id}"));
    }
}
