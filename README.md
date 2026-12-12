# greed

Greed is a tool for automating trades 📈

| **Note:** Use at your own risk! This tool is in active development and may have bugs! |
|---------------------------------------------------------------------------------------|

# Investment Platforms

Currently, Greed supports the following investment platforms:

* [Alpaca](https://alpaca.markets/)

## Credentials

### Alpaca

To use Alpaca add the following variables to your environment:

```env
export APCA_API_KEY_ID='<live_key_id>'
export APCA_API_SECRET_KEY='<live_secret_key>'

# The below can be used for paper trading. Invoke greed with -s to use paper trading.
export SIMULATED_APCA_API_KEY_ID='<paper_key_id>'
export SIMULATED_APCA_API_SECRET_KEY='<paper_secret_key>'
```

# Installing

From a checkout of this repository:

```bash
cargo install --path . --locked
```

Keep `--locked`: it builds with the dependency versions in `Cargo.lock`, including the DuckDB version
that reads and writes your `greed.duckdb` files. A database created by a newer DuckDB can't be opened
by an older build.

The default build compiles DuckDB from source (the `bundled` feature), which takes a while. For quicker
development builds, use `cargo dbuild`, `cargo dtest` or `cargo dclippy`; these disable the `bundled`
feature and link a prebuilt libduckdb that is downloaded once at build time.

# Running Greed 🚀

To run Greed in a simulated environment, you can use the following command:

```bash
greed run -s <path_to_config>
```

To run Greed in a live environment, you can use the following command:

```bash
greed run <path_to_config>
```

To record portfolio status and minute-by-minute price bars, and the orders greed places (with their fills and slippage), to the local DuckDB database (so the `history status` / `history prices` / `history orders` / `history slippage` commands have data to show), add `--record-history`:

```bash
greed run --record-history <path_to_config>
```

The DuckDB database file is created only when `--record-history` is passed; without it, `greed run` and `greed server` leave no database file on disk. When recording, the file (`greed.duckdb`) is created next to the config file you pass in by default. Use `--db-path` to override this, and to point `history status` / `history prices` / `history orders` / `history slippage` (which have no config file to colocate with, so they default to the current directory) at that same location:

```bash
greed run --record-history --db-path /data/greed.duckdb <path_to_config>
greed history status --db-path /data/greed.duckdb
```

# Configuration

## Simple Configuration

Greed supports a simple CSV format for simple configurations. The following is an example configuration:

```csv
asset,amount,buy,sell,skip
$VTI ,50.0  ,5.0,1.0 ,false
SPY  ,25.0  ,1.0,    ,false
SKIP ,30.0  ,1.0,1.0 ,true
VEA  ,25.0  ,   ,2.0 ,
```

The following columns are supported:

* `asset`: The asset to trade
* `amount`: The amount of the asset buy, as a percentage of the total portfolio.
* `buy`: The percentage below the median price to buy the asset.
* `sell`: The percentage of gains to buy the asset.
* `skip`: If true, this row will be skipped. This can be useful if your sheet has rows which you don't intend to be part
  of the configuration.

## Advanced Configuration

For more advanced configurations, Greed supports a TOML configuration file. The following is an example configuration:

```toml
# The interval between each tactic run in seconds
interval = 300
# The platform to use for trading (alpaca)
platform = "alpaca"

[[tactics]]
# Each tactic can have an optional name
name = "ETF"

# Each stategy has for, when and do rules.
# In the following example we are buying $VTI when it is below the median price by 5% and selling when the gain is above 5%
[tactics.buy]
for = { stock = "$VTI" }
when = { below_median_percent = 5.0 }
do = { buy_percent = 10 }

# You can have as many tactics as you'd like in a single configuration.
[tactics.sell]
for = { stock = "$VTI" }
when = { gain_above_percent = 5.0 }
do = { sell_all = true }

[[tactics]]
name = "All Positions"

# This tactic applies to all current positions in your portfolio not configured in the other tactics or strategies.
[tactics.sell]
for = { all_other_positions = true }
when = { gain_above_percent = 10.0 }
do = { sell_all = true }

[[tactics]]
name = "Chaos"

[tactics.buy]
for = { stock = "$UVXY" }
when = { below_median_percent = 2.0, median_period = "week" }
do = { buy_percent = 5 }

[tactics.sell]
for = { stock = "$UVXY" }
when = { gain_above_percent = 3.0 }
do = { sell_all = true }
```