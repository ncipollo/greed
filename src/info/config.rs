const EXAMPLE: &str = r#"platform = "alpaca"
interval = 60

[[strategies]]
name = "Core"
portfolio_percent = 100.0
path = "strategy.toml"

[[tactics]]
name = "ETF"

[tactics.buy]
for = { stock = "VTI" }
when = { below_median_percent = 5.0, median_period = "month" }
do = { buy_percent = 10.0 }

[tactics.sell]
for = { stock = "VTI" }
when = { gain_above_percent = 5.0 }
do = { sell_all = true }
"#;

pub fn render() -> String {
    format!(
        r#"GREED: CONFIG (greed.toml)

The main config is a TOML file passed to `greed run <PATH>` / `greed server <PATH>`.
Generate a starter with `greed init greed`.

KEYS (all optional)
  platform    string   trading platform; only "alpaca" (default)
  interval    integer  seconds between trading loop ticks (default 60)
  reload_on_change
              boolean  reload TOML strategy files when they change, without a
                       restart (default false); also covers this file
  strategies  array    [[strategies]] entries, see `greed info strategy`
  tactics     array    [[tactics]] entries, see `greed info tactic`

Top-level `tactics` and `strategies` can be combined. A config with only
`tactics` is the simplest form. Use strategies to split the portfolio between
several tactic files.

RELOADING
  With `reload_on_change = true`, `greed run` and `greed server` check this
  file and each TOML strategy file every tick and apply changes to `interval`,
  `strategies` and `tactics`. CSV files are always checked. Changing
  `platform` needs a restart. If a listed strategy file can't be loaded,
  nothing from the new main config is applied until it can. An empty file is applied as written. A missing or unreadable file
  keeps the last good version and logs a warning. Backtests never reload.

For a CSV alternative see `greed info config-simple`.

AS JSON (HTTP server)
  `POST /backfill` and `POST /backtest` take this same structure as JSON under
  a "config" key: tables become objects, [[tactics]] and [[strategies]] become
  arrays, same key names and defaults. A complete request is in
  `greed info server`; the TOML EXAMPLE below is
  {{"platform":"alpaca","interval":60,"strategies":[...],"tactics":[...]}}.

EXAMPLE
{EXAMPLE}"#
    )
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::Config;

    #[test]
    fn example_parses_as_config() {
        let config: Config = toml::from_str(EXAMPLE).expect("example should parse");
        assert_eq!(config.interval, 60);
        assert_eq!(config.strategies.len(), 1);
        assert_eq!(config.tactics.len(), 1);
    }

    #[test]
    fn example_as_json_is_the_same_config() {
        let from_toml: Config = toml::from_str(EXAMPLE).unwrap();
        let json = toml::from_str::<serde_json::Value>(EXAMPLE).unwrap();
        let from_json: Config = serde_json::from_value(json).unwrap();

        assert_eq!(from_json, from_toml);
    }

    #[test]
    fn points_at_the_json_form() {
        let page = render();

        assert!(page.contains("AS JSON"));
        assert!(page.contains("greed info server"));
    }
}
