use crate::server::examples::{pretty, request_example, response_example};
use crate::server::routes::ServerRoute;
use crate::server::DEFAULT_PORT;

pub fn render() -> String {
    let mut out = format!(
        r#"GREED: HTTP SERVER

`greed server <CONFIG> [--host ADDR] [--port PORT]` runs the trading loop and serves a JSON
HTTP API (default port {DEFAULT_PORT}). It lets other processes observe a live run
without contending for the DuckDB write lock. All endpoints return JSON.

By default the server binds loopback (127.0.0.1), reachable only from this
machine. `--host 0.0.0.0` (or a specific interface IP) exposes it on the
network. The API has NO authentication: anyone who can reach it can read
account, position and order data. Prefer a specific trusted interface.

ENDPOINTS
"#
    );
    for route in ServerRoute::all() {
        out.push_str(&format!(
            "  {:<4} {}\n        {}\n",
            route.method(),
            route.path(),
            route.description()
        ));
    }
    out.push_str(DETAILS);
    out.push_str(&request_bodies());
    out.push_str(TAIL);
    out
}

/// The JSON request and response examples, rendered from the same source as `GET /routes`.
fn request_bodies() -> String {
    let section = |title: &str, route: ServerRoute| {
        let request = request_example(route).expect("a job route has a request example");
        let response = response_example(route).expect("a job route has a response example");
        format!(
            "  {title}\n{}\n\n  -> 202\n{}\n\n",
            pretty(&request, 4),
            pretty(&response, 4)
        )
    };
    let jobs = response_example(ServerRoute::Job).expect("the job route has a response example");
    format!(
        "\nREQUEST BODIES (JSON; every option except \"config\" is optional)\n{}{}  GET /jobs/{{id}}: the four shapes a job can be in (pending, running, complete, failed)\n{}\n\n  The same examples are served as data by GET /routes (\"request\" and \"response\" per route).\n  \"config\" is greed's TOML config expressed as JSON; see `greed info config`.\n",
        section("POST /backtest", ServerRoute::Backtest),
        section("POST /backfill", ServerRoute::Backfill),
        pretty(&jobs, 4)
    )
}

const DETAILS: &str = r#"
PARAMETERS (query string)
  /status           full=true|false (default false): include positions and orders
  /quote            symbols=VTI,SPY (required, comma-separated; 400 if empty)
  /analyze          symbols=VTI,SPY (required, comma-separated; 400 if empty)
  /history/status   range: from=2026-10-15 | from=2026-10-15 14:00 [&to=...],
                    or last_hour=true, hours=N, days=N (to defaults to now)
                    interval=30s|5m|1h|1d (optional: average per interval, else raw rows)
  /history/prices   recorded minute bars (open/high/low/close/volume); same range
                    params as /history/status, plus symbols=VTI,SPY (optional;
                    omitted = all recorded symbols; case-insensitive). With
                    interval=, bars roll up to one OHLCV bar per symbol per interval
  /history/orders   orders greed recorded when it placed them (needs `greed run --record-history`),
                    with fill price and slippage in bps once filled (positive = worse than the
                    quote seen at submission); same range params as /history/status plus
                    symbols=VTI,SPY (optional; interval is ignored). Not the broker view: /orders
  /history/slippage mean and median slippage in bps of those recorded orders, overall and per
                    symbol, with the order count behind each and how many orders were left
                    out (no slippage calculated); same range params and symbols as
                    /history/orders. Positive = worse than the quote seen at submission
  /init             config_type=greed|strategy (required; no request body)
  /backfill         JSON body (required; full example under REQUEST BODIES): "config" is the
                    greed config as JSON, in the same shape as its TOML (see `greed info
                    config`); every symbol it trades is backfilled. Optional:
                    from, to, days, months, years (same rules as `greed backfill`; default
                    the last year), is_simulated (default false), requests_per_minute.
                    Strategy files the config names are read relative to the directory of
                    the config the server was started with. No dry-run: use the CLI
  /backtest         JSON body (required; full example under REQUEST BODIES): "config" as for
                    /backfill (see also `greed info backtest`). Optional: from, to,
                    days, months, years (as for `greed backtest`; the range is pinned to explicit
                    times when the request arrives), starting_cash (default 100000), fee,
                    slippage_bps, is_simulated, no_backfill (skip the backfill job and simulate
                    over the stored bars). No trace option: the result is the summary only
  /jobs/{id}        id: the job id the backfill and backtest endpoints return (a UUID);
                    results stay available about 24 hours after a job finishes

RESPONSES
  GET /ping          {"message":"pong"}
  GET /server/info   {"version":"...","platform":"alpaca","simulated":false}
  GET /status        portfolio status: account, plus positions/orders when full=true
  GET /orders        JSON array of recent orders
  GET /quote         {"quotes":[...]}
  GET /analyze       JSON array of per-symbol bar analysis
  GET /history/status|prices|orders
                     JSON array of records (or rollups when interval is set);
                     [] when no history database exists yet
  GET /history/slippage  one JSON object {"overall":{"orders":N,"mean_bps":..,"median_bps":..},
                     "by_symbol":[{"symbol":..,"orders":..,...}],"excluded_orders":N};
                     "overall" is null and "by_symbol" empty when there is nothing to report
  POST /init         {"filename":"greed.toml","content":"..."}; never writes to disk
  POST /backfill     202 {"job_id":"...","status":"/jobs/<job_id>"}; poll that path. The job
                     result is the backfill summary (see GET /jobs/{id})
  POST /backtest     202 {"backfill":{"job_id":"...","status":"/jobs/<id>"},"backtest":{...}};
                     "backfill" is null with no_backfill. The two jobs are queued together, so
                     nothing runs between them; if the backfill fails the backtest is skipped
  GET /jobs/{id}     one JSON object tagged by "status":
                     {"status":"pending","position":2}  (1 = next to run)
                     {"status":"running","phase":"Simulating"}  (phase may be null)
                     {"status":"complete","result":{"type":"backfill"|"backtest",...}}
                     {"status":"failed","message":"..."}  (still HTTP 200: the lookup worked)
                     a backfill result has total_inserted, requests_made, failed_windows and
                     failure_lines; a backtest result has range, starting_cash, final_value,
                     return_percent, trade_count, unfilled_orders and costs
  GET /routes        {"routes":[{"method":"GET","path":"/ping","description":"..."}]}; routes with
                     a documented body also carry "request" and/or "response" example JSON

ERRORS
  Every non-2xx response has the JSON body {"message":"..."}:
    400  bad or missing parameter (e.g. {"message":"missing config_type"})
    404  unknown or expired resource (e.g. a job id the queue never issued)
    500  upstream/platform or internal failure

EXAMPLES
  curl localhost:7777/ping
  curl 'localhost:7777/quote?symbols=VTI,SPY'
  curl 'localhost:7777/history/status?hours=6&interval=5m'
  curl -X POST 'localhost:7777/init?config_type=strategy'
  curl -X POST localhost:7777/backfill -H 'content-type: application/json' -d @backfill.json
  curl -X POST localhost:7777/backtest -H 'content-type: application/json' -d @backtest.json
  curl localhost:7777/jobs/<job-id>
  curl localhost:7777/routes
"#;

const TAIL: &str = r#"
EDGE CASES
  from/to and days/months/years are mutually exclusive: mixing them is a 400.
  no_backfill makes "backfill" null in the POST /backtest response (one job, not two).
  Strategy files a config names are read from the directory of the config the server
  was started with; with none, the request is a 400.
  A finished job's result is kept about 24 hours; after that /jobs/{id} is a 404.
"#;

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn page_lists_every_route() {
        let page = render();
        for route in ServerRoute::all() {
            let line = format!("{:<4} {}\n", route.method(), route.path());
            assert!(
                page.contains(&line),
                "missing {} {}",
                route.method(),
                route.path()
            );
        }
    }

    #[test]
    fn page_shows_the_full_request_bodies() {
        let page = render();
        for route in [ServerRoute::Backtest, ServerRoute::Backfill] {
            let request = request_example(route).unwrap();
            assert!(page.contains(&pretty(&request, 4)), "{route:?}");
        }
        assert!(page.contains("REQUEST BODIES"));
        assert!(page.contains("GET /routes"));
        assert!(!page.contains(r#"{"config":{...}"#));
    }

    #[test]
    fn page_documents_the_edge_cases() {
        let page = render();

        assert!(page.contains("mutually exclusive"));
        assert!(page.contains("null in the POST /backtest response"));
        assert!(page.contains("24 hours"));
    }

    #[test]
    fn page_documents_error_shape() {
        assert!(render().contains(r#"{"message":"...""#));
    }
}
