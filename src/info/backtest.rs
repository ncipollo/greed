pub fn render() -> String {
    r#"GREED: BACKTEST

`greed backtest <CONFIG>` replays a greed config against stored historical
minute bars and prints how it would have done. It trades a simulated account;
it never places orders, and the simulation itself makes no network calls and
no database writes. Only the preflight backfill of missing bars uses an
account (the live one, or the paper one with -s).

USAGE
  greed backtest <CONFIG> [OPTIONS]
  CONFIG is any config that `greed run` accepts (see `greed info config`).

OPTIONS
  --starting-cash N        starting buying power of the simulated account
                           (default 100000)
  --from D, --to D         explicit range, e.g. "2026-10-15" or "2026-10-15 14:00"
                           (UTC). --to needs --from and defaults to now; a bare
                           --to date includes that whole day.
  --days N, --months N,    range covering the last N days / months / years.
  --years N                Cannot be combined with --from.
                           With no range option the window is the last year.
  -s, --is-simulated       backfill missing bars with the paper account's
                           credentials (SIMULATED_APCA_*), not the live ones
  --no-backfill            skip the backfill: simulate over the bars already
                           stored, never fetching or writing. Missing data is
                           warned about on stderr, not an error.
  --db-path PATH           DuckDB file holding the bars. Defaults to greed.duckdb
                           next to the config.
  --trace PATH             write a trace of the run. The format comes from the
                           extension: .json, .toml, or .html (a self-contained
                           page you can open offline).
  --fee DOLLARS            flat fee charged on every fill (default 0)
  --slippage-bps BPS       move every fill price against you by this many basis
                           points: up for buys, down for sells; 100 bps = 1%
                           (default 0)
  -v, --verbose            turn logging on (it is off by default) and show every
                           simulated interval and the strategies' own per-tick
                           logging

HOW IT RUNS
  1. Preflight: the stored bars are checked against the range. Anything missing
     is backfilled first from the platform named in the config, using the live
     account unless -s is given (the same gap-only fetch as `greed backfill`;
     see `greed info backfill`). If the data is already stored, no platform
     is created and no network is used.
     If some windows can't be fetched, the others are still saved and the
     backtest stops, listing them; run it again to fetch only those.
     With --no-backfill this step only checks coverage: no platform is created,
     nothing is fetched or written, and any gaps are reported as warnings on
     stderr before the run carries on over what is stored. Expect different
     results than a full backfill would give wherever bars are missing.
  2. Simulation: the bars are loaded into memory and a simulated clock steps
     through the range at the config's interval, running every strategy once
     per step.

SIMULATION MODEL
  The simulated clock steps through the range at the config's interval.
  Strategies only ever see bars at or before the clock, never later ones.
  Orders are market orders. An order placed at one step waits and fills at the
  open of the first bar after the decision, never at the price the strategy
  just saw; cash and holdings are checked when it fills, not when it is placed.
  Limit, stop and bracket orders are rejected as unsupported.
  Fees and slippage default to 0, a free and frictionless market.
  Stretches with no bar for 15 minutes count as the market being closed and are
  skipped. Orders still waiting when the range ends are reported as unfilled.
  Holdings are valued at the last known close, however old.

OUTPUT
  Progress (phases, one line per month, and with -v every interval) goes to
  STDERR. The result goes to STDOUT, so `greed backtest cfg.toml > result.txt`
  captures only the result: the range, starting cash, trade count, the
  assumptions used (fill rule, fee, slippage), any unfilled orders, the return
  and the final value. Without -v no logs are printed at all, warnings
  included; a run that fails still prints its error.

TRACE
  --trace records every trade and rejected order (time, strategy, tactic,
  symbol, side, quantity, price, fee, slippage, cash and value afterwards), a
  portfolio-value point per simulated day, and the assumptions the run used
  (fill rule, order types, fee, slippage, starting cash, interval, closed-market
  rule and each order that never filled). The .html page adds a chart and
  filters for browsing it.

HTTP
  `greed server` offers this as `POST /backtest`: the config goes in the JSON body
  under "config" instead of a path, and the options map to snake_case keys (from,
  to, days, months, years, starting_cash, fee, slippage_bps, is_simulated,
  no_backfill). There is no trace, db-path or verbose equivalent; the job result
  is the summary only. It returns links to poll at `GET /jobs/{id}`. A full
  request and the response shapes are in `greed info server` and in `GET /routes`.

EXAMPLES
  greed backtest greed.toml --months 6
  greed backtest greed.toml -s --months 6
  greed backtest greed.toml --months 6 --no-backfill
  greed backtest greed.toml --from 2026-01-01 --fee 1 --slippage-bps 5 --trace run.html
"#
    .to_string()
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn states_the_fill_rule_and_the_output_split() {
        let page = render();

        assert!(page.contains("open of the first bar after the decision"));
        assert!(page.contains("STDERR"));
        assert!(page.contains("STDOUT"));
        assert!(page.contains("--no-backfill"));
        assert!(page.contains("POST /backtest"));
        assert!(page.contains("greed info server"));
    }
}
