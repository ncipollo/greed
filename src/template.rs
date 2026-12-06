pub fn greed_config_template() -> &'static str {
    r#"# Greed configuration file

# Platform to use for trading. Currently only "alpaca" is supported.
platform = "alpaca"

# How often (in seconds) to run the trading loop.
interval = 60

# Strategies allow you to compose multiple tactic configs together.
# Each strategy references a file path, and gets a share of your portfolio.
# [[strategies]]
# name = "My Strategy"
# portfolio_percent = 100.0   # Percentage of portfolio allocated to this strategy
# path = "strategy.toml"      # Path to a local tactic config file

# Tactics define buy/sell rules for individual assets.
# [[tactics]]
# name = "ETF"
# [tactics.buy]
# for = { stock = "VTI" }
# when = { below_median_percent = 5.0, median_period = "month" }
# do = { buy_percent = 10.0 }
# [tactics.sell]
# for = { stock = "VTI" }
# when = { gain_above_percent = 5.0 }
# do = { sell_all = true }
"#
}

pub fn strategy_config_template() -> &'static str {
    r#"# Strategy configuration file
# A strategy defines buy/sell tactics for one or more assets.

# Platform to use for trading. Currently only "alpaca" is supported.
platform = "alpaca"

# How often (in seconds) to run the trading loop.
interval = 60

# Each [[tactics]] block defines buy/sell rules for one asset.
[[tactics]]
name = "VTI"

[tactics.buy]
for = { stock = "VTI" }
when = { below_median_percent = 1.0 }
do = { buy_percent = 25 }

[tactics.sell]
for = { stock = "VTI" }
when = { gain_above_percent = 1.0 }
do = { sell_all = true }
"#
}
