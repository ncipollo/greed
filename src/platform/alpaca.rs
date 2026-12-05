use apca::api::v2::order::CreateReq;
use apca::api::v2::orders::{ListReq, Status};
use apca::api::v2::{account, order, orders, positions};
use apca::data::v2::bars::ListReq as BarsReq;
use apca::data::v2::{bars, last_quotes};
use apca::Client;
use async_trait::async_trait;
use chrono::Utc;
use itertools::Itertools;
use log::info;

use crate::asset::AssetSymbol;
use crate::error::GreedError;
use crate::pager;
use crate::platform::account::Account;
use crate::platform::alpaca::factory::create_alpaca_client;
use crate::platform::args::PlatformArgs;
use crate::platform::bar::bar_request::BarRequest;
use crate::platform::bar::time_frame::TimeFrame;
use crate::platform::bar::Bar;
use crate::platform::bars::Bars;
use crate::platform::order::Order;
use crate::platform::position::Position;
use crate::platform::quote::Quote;
use crate::platform::rate_limit::RateLimit;
use crate::platform::request::OrderRequest;
use crate::platform::FinancialPlatform;
use crate::rate_limiter::RateLimiter;

mod convert_account;
mod convert_asset_class;
mod convert_bar;
mod convert_order;
mod convert_position;
mod convert_quote;
mod convert_request;
mod convert_side;
mod convert_symbol;
mod factory;
mod retry;

/// Alpaca's Basic (free) market data plan allows 200 requests per minute. Accounts on a
/// higher plan (e.g. Algo Trader Plus, 10,000/min) can raise it with `PlatformArgs::requests_per_minute`.
const FREE_TIER_REQUESTS_PER_MINUTE: u32 = 200;

pub struct AlpacaPlatform {
    client: Client,
    rate_limit: RateLimit,
    limiter: RateLimiter,
}

impl AlpacaPlatform {
    pub fn new(runner_args: &PlatformArgs) -> Result<Self, GreedError> {
        let rate_limit = rate_limit_for(runner_args)?;
        Ok(Self {
            client: create_alpaca_client(runner_args.is_simulated)?,
            rate_limit,
            limiter: RateLimiter::new(rate_limit),
        })
    }

    async fn replace_invalid_quotes(&self, quotes: Vec<Quote>) -> Vec<Quote> {
        let mut valid_quotes = Vec::new();
        for quote in quotes {
            let valid_quote = self.replace_invalid_quote(quote).await;
            valid_quotes.push(valid_quote);
        }
        valid_quotes
    }

    async fn replace_invalid_quote(&self, quote: Quote) -> Quote {
        if quote.valid_ask() && quote.valid_bid() {
            return quote;
        }

        info!(
            "invalid quote {}, attempting to fetch prices from bar",
            quote.symbol.symbol
        );

        let end_time = Utc::now();
        let start_time = end_time - chrono::Duration::minutes(1);
        let bars_request = BarRequest {
            symbol: quote.symbol.clone(),
            limit: Some(1),
            start: start_time,
            end: end_time,
            timeframe: TimeFrame::OneMinute,
        };
        self.bars(bars_request)
            .await
            .map(Quote::from)
            .unwrap_or(quote)
    }
}

#[async_trait]
impl FinancialPlatform for AlpacaPlatform {
    async fn account(&self) -> Result<Account, GreedError> {
        let alpaca_account = retry::with_backoff(retry::is_transport_error, || async {
            self.limiter.acquire().await;
            self.client.issue::<account::Get>(&()).await
        })
        .await?;
        Ok(alpaca_account.into())
    }

    async fn bars(&self, bars_request: BarRequest) -> Result<Bars, GreedError> {
        let symbol = bars_request.symbol.clone();
        let alpaca_request: BarsReq = bars_request.into();
        let all_alpaca_bars = pager::fetch_all(|page| async {
            let mut page_request = alpaca_request.clone();
            page_request.page_token = page;

            let response = retry::with_backoff(is_retryable_bars_error, || async {
                self.limiter.acquire().await;
                self.client.issue::<bars::List>(&page_request).await
            })
            .await?;
            Ok((response.bars, response.next_page_token))
        })
        .await?;
        let all_bars = all_alpaca_bars
            .into_iter()
            .map(|b| b.into())
            .collect::<Vec<Bar>>();
        Ok(Bars {
            symbol,
            bars: all_bars,
        })
    }

    async fn latest_quotes(&self, symbols: &[AssetSymbol]) -> Result<Vec<Quote>, GreedError> {
        let symbol_strings = symbols.iter().map(|s| &s.symbol).collect::<Vec<_>>();
        let latest_req = apca::data::v2::last_quotes::GetReqInit {
            ..Default::default()
        }
        .init(symbol_strings);

        let result = retry::with_backoff(retry::is_transport_error, || async {
            self.limiter.acquire().await;
            self.client.issue::<last_quotes::Get>(&latest_req).await
        })
        .await?;
        let quotes: Vec<Quote> = result.into_iter().map(|q| q.into()).collect();
        let valid_quotes = self.replace_invalid_quotes(quotes).await;
        Ok(valid_quotes)
    }

    async fn place_order(&self, order_request: OrderRequest) -> Result<Order, GreedError> {
        // Not retried: a request that failed in transit may still have placed the order.
        self.limiter.acquire().await;
        let order_req: CreateReq = order_request.into();
        let order = self.client.issue::<order::Create>(&order_req).await?;
        Ok(order.into())
    }

    async fn positions(&self) -> Result<Vec<Position>, GreedError> {
        let alpaca_positions = retry::with_backoff(retry::is_transport_error, || async {
            self.limiter.acquire().await;
            self.client.issue::<positions::List>(&()).await
        })
        .await?;
        let positions: Vec<Position> = alpaca_positions.into_iter().map_into().collect();
        Ok(positions)
    }

    async fn open_orders(&self) -> Result<Vec<Order>, GreedError> {
        let orders_req = orders::ListReq {
            status: Status::Open,
            ..ListReq::default()
        };
        let alpaca_orders = retry::with_backoff(retry::is_transport_error, || async {
            self.limiter.acquire().await;
            self.client.issue::<orders::List>(&orders_req).await
        })
        .await?;
        let orders: Vec<Order> = alpaca_orders.into_iter().map_into().collect();
        Ok(orders)
    }

    async fn recent_orders(&self) -> Result<Vec<Order>, GreedError> {
        let orders_req = orders::ListReq {
            status: Status::All,
            ..ListReq::default()
        };
        let alpaca_orders = retry::with_backoff(retry::is_transport_error, || async {
            self.limiter.acquire().await;
            self.client.issue::<orders::List>(&orders_req).await
        })
        .await?;
        let orders: Vec<Order> = alpaca_orders.into_iter().map_into().collect();
        Ok(orders)
    }

    fn rate_limit(&self) -> Option<RateLimit> {
        Some(self.rate_limit)
    }
}

fn rate_limit_for(args: &PlatformArgs) -> Result<RateLimit, GreedError> {
    RateLimit::per_minute(
        args.requests_per_minute
            .unwrap_or(FREE_TIER_REQUESTS_PER_MINUTE),
    )
}

fn is_retryable_bars_error(error: &apca::RequestError<bars::ListError>) -> bool {
    is_rate_limited(error) || retry::is_transport_error(error)
}

fn is_rate_limited(error: &apca::RequestError<bars::ListError>) -> bool {
    matches!(
        error,
        apca::RequestError::Endpoint(bars::ListError::RateLimitExceeded(_))
    )
}

#[cfg(test)]
mod test {
    use super::*;
    use apca::ApiInfo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A server that hangs up on the first request without answering, which is
    /// what hyper reports as `IncompleteMessage`, then answers `[]`.
    async fn flaky_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move {
            let mut request = [0; 4096];
            let (mut first, _) = listener.accept().await.expect("accept");
            let _read = first.read(&mut request).await.expect("read");
            drop(first);
            let (mut second, _) = listener.accept().await.expect("accept");
            let _read = second.read(&mut request).await.expect("read");
            second
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n[]")
                .await
                .expect("write");
        });
        url
    }

    #[tokio::test]
    async fn reads_survive_a_dropped_connection() {
        let api_info =
            ApiInfo::from_parts(flaky_server().await, "key", "secret").expect("api info");
        let rate_limit = RateLimit::per_minute(10_000).expect("valid limit");
        let platform = AlpacaPlatform {
            client: Client::new(api_info),
            rate_limit,
            limiter: RateLimiter::new(rate_limit),
        };

        let positions = platform.positions().await.expect("retried request");

        assert!(positions.is_empty());
    }

    #[test]
    fn rate_limit_defaults_to_the_free_tier() {
        let limit = rate_limit_for(&PlatformArgs::default()).expect("valid limit");
        assert_eq!(limit, RateLimit::per_minute(200).unwrap());
    }

    #[test]
    fn rate_limit_override_replaces_the_default() {
        let args = PlatformArgs {
            requests_per_minute: Some(10_000),
            ..Default::default()
        };
        let limit = rate_limit_for(&args).expect("valid limit");
        assert_eq!(limit, RateLimit::per_minute(10_000).unwrap());
    }

    #[test]
    fn rate_limit_override_of_zero_is_rejected() {
        let args = PlatformArgs {
            requests_per_minute: Some(0),
            ..Default::default()
        };
        assert!(rate_limit_for(&args).is_err());
    }

    #[test]
    fn only_rate_limit_errors_count_as_rate_limited() {
        let rate_limited =
            apca::RequestError::Endpoint(bars::ListError::RateLimitExceeded(Ok(apca::ApiError {
                message: String::new(),
            })));
        let other = apca::RequestError::Endpoint(bars::ListError::InvalidInput(Err(Vec::new())));
        assert!(is_rate_limited(&rate_limited));
        assert!(!is_rate_limited(&other));
    }
}
