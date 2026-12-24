const EXAMPLE: &str = r#"[[strategies]]
name = "Core"
portfolio_percent = 85.0
path = "strategy.toml"

[[strategies]]
name = "Simple"
portfolio_percent = 15.0
path = "simple.csv"
"#;

pub fn render() -> String {
    format!(
        r#"GREED: STRATEGIES

Strategies compose several tactic sources into one config and give each a
share of the portfolio. They are [[strategies]] entries in the main config
(see `greed info config`).

KEYS
  name               string  label for the strategy (default empty)
  portfolio_percent  number  share of the portfolio for this strategy (default 100)
  path               string  tactic file: TOML (`greed init strategy`) or .csv
                             (`greed info config-simple`); chosen by extension

Relative paths are resolved against the main config file.

CSV strategy files are reloaded when they change. TOML strategy files are too
if the main config sets `reload_on_change = true` (see `greed info config`).

EXAMPLE
{EXAMPLE}"#
    )
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::strategy::StrategyConfig;
    use crate::config::Config;

    #[test]
    fn example_parses_as_strategies() {
        let config: Config = toml::from_str(EXAMPLE).expect("example should parse");
        assert_eq!(config.strategies.len(), 2);
        assert!(matches!(
            config.strategies[0],
            StrategyConfig::LocalFile { .. }
        ));
    }
}
