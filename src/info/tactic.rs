const EXAMPLE: &str = r#"[[tactics]]
name = "VTI"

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
    let body = r#"GREED: TACTICS

A tactic is a [[tactics]] entry (in the main config or a strategy `path` file)
with a `name` and optional `buy` and `sell` rules. Each rule has three parts:
`for` (which assets), `when` (the condition), `do` (the action).

KEYS
  name  string  label for the tactic
  buy   rule    [tactics.buy]
  sell  rule    [tactics.sell]
  rule keys: for, when, do (inline tables)

FOR (default: nothing)
  { stock = "VTI" }                 a single symbol
  { any_of = ["VTI", "SPY"] }       any of these symbols
  { all_other_positions = true }    every other position held
  { nothing = true }                matches nothing

WHEN (default: always)
  { always = true }
  { never = true }
  { below_median_percent = 5.0, median_period = "month" }
        buy when the ask price is at least this percent below the median
        price of a past window. median_period picks the window:
          "day"    the previous trading day, minute bars
          "week"   the last 7 days, hourly bars
          "month"  the last 30 days, daily bars (default)
        Every window ends yesterday, so today is never included. The median
        is taken over each bar's (low + high) / 2. The rule does nothing,
        and logs a warning, when a symbol has no quote or no bars.
        "day" skips weekends only, so on the day after a market holiday its
        window is empty and "day" buys will not fire.
        CSV configs cannot set median_period; they always use "month".
  { gain_above_percent = 5.0 }      position gain exceeds this percent
  { all_of = [ {...}, {...} ] }
        combine other `when` conditions; all of them must hold
        (the older spelling `all_off` is still accepted)

DO (default: nothing)
  { buy_percent = 10.0 }            buy this percent of the portfolio
  { sell_all = true }               sell the whole position
  { nothing = true }

A `for`, `when` or `do` table that matches none of the forms above is a parse
error. Unknown keys elsewhere (such as a mistyped `whn` next to `for` and `do`,
or an extra key inside a table that does match) are ignored and the default
is used, so double-check spelling.

EXAMPLE
"#;
    format!("{body}{EXAMPLE}")
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::config::tactic::r#do::DoConfig;
    use crate::config::tactic::r#for::ForConfig;
    use crate::config::tactic::when::WhenConfig;
    use crate::config::Config;

    #[test]
    fn example_parses_with_expected_variants() {
        let config: Config = toml::from_str(EXAMPLE).expect("example should parse");
        let tactic = &config.tactics[0];
        assert!(matches!(tactic.buy.for_config, ForConfig::Stock { .. }));
        assert!(matches!(
            tactic.buy.when_config,
            WhenConfig::BelowMedian { .. }
        ));
        assert!(matches!(tactic.buy.do_config, DoConfig::Buy { .. }));
        assert!(matches!(tactic.sell.do_config, DoConfig::SellAll { .. }));
    }

    #[test]
    fn explains_the_median_windows() {
        let text = render();
        for expected in [
            "previous trading day",
            "last 7 days",
            "last 30 days",
            "ask price",
            "(low + high) / 2",
            "day after a market holiday",
            "CSV configs cannot set median_period",
        ] {
            assert!(text.contains(expected), "missing: {expected}");
        }
    }
}
