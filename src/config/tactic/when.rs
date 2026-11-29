use crate::config::quote_fetcher_config::QuoteFetcherConfig;
use crate::config::tactic::median::MedianPeriod;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum WhenConfig {
    AllOf {
        /// `all_off` is the original, misspelled key; configs that still use it keep working.
        #[serde(alias = "all_off")]
        all_of: Vec<WhenConfig>,
    },
    Always {
        always: bool,
    },
    BelowMedian {
        below_median_percent: f64,
        #[serde(default)]
        median_period: MedianPeriod,
    },
    GainAbove {
        gain_above_percent: f64,
    },
    Never {
        never: bool,
    },
}

impl Default for WhenConfig {
    fn default() -> Self {
        Self::Always { always: true }
    }
}

impl QuoteFetcherConfig for WhenConfig {
    fn should_fetch_quotes(&self) -> bool {
        match self {
            WhenConfig::AllOf { all_of } => {
                all_of.iter().any(|config| config.should_fetch_quotes())
            }
            WhenConfig::Always { .. } => false,
            WhenConfig::BelowMedian { .. } => true,
            WhenConfig::GainAbove { .. } => false,
            WhenConfig::Never { .. } => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default() {
        assert_eq!(WhenConfig::Always { always: true }, Default::default())
    }

    #[test]
    fn should_fetch_quotes_all_of() {
        let all_of = WhenConfig::AllOf {
            all_of: vec![
                WhenConfig::Always { always: true },
                WhenConfig::BelowMedian {
                    below_median_percent: 10.0,
                    median_period: MedianPeriod::default(),
                },
            ],
        };
        assert!(all_of.should_fetch_quotes());
    }

    #[test]
    fn should_fetch_quotes_all_of_without_quotes() {
        let all_of = WhenConfig::AllOf {
            all_of: vec![
                WhenConfig::Always { always: true },
                WhenConfig::GainAbove {
                    gain_above_percent: 10.0,
                },
                WhenConfig::Never { never: true },
            ],
        };
        assert!(!all_of.should_fetch_quotes());
    }

    #[derive(Debug, Deserialize, Serialize)]
    struct Wrapper {
        when: WhenConfig,
    }

    fn all_of_example() -> WhenConfig {
        WhenConfig::AllOf {
            all_of: vec![
                WhenConfig::Always { always: true },
                WhenConfig::GainAbove {
                    gain_above_percent: 5.0,
                },
            ],
        }
    }

    #[test]
    fn parses_all_of() {
        let toml = "when = { all_of = [ { always = true }, { gain_above_percent = 5.0 } ] }";
        let parsed: Wrapper = toml::from_str(toml).expect("all_of should parse");
        assert_eq!(all_of_example(), parsed.when);
    }

    #[test]
    fn parses_the_old_all_off_spelling_as_all_of() {
        let toml = "when = { all_off = [ { always = true }, { gain_above_percent = 5.0 } ] }";
        let parsed: Wrapper = toml::from_str(toml).expect("all_off should still parse");
        assert_eq!(all_of_example(), parsed.when);
    }

    #[test]
    fn serializes_as_all_of() {
        let wrapper = Wrapper {
            when: all_of_example(),
        };
        let toml = toml::to_string(&wrapper).expect("should serialize");
        assert!(toml.contains("all_of"));
        assert!(!toml.contains("all_off"));
    }

    #[test]
    fn rejects_both_spellings_in_one_table() {
        let toml = "when = { all_of = [ { always = true } ], all_off = [ { never = true } ] }";
        assert!(toml::from_str::<Wrapper>(toml).is_err());
    }

    #[test]
    fn should_fetch_quotes_always() {
        let always = WhenConfig::Always { always: true };
        assert!(!always.should_fetch_quotes());
    }

    #[test]
    fn should_fetch_quotes_below_median() {
        let below_median = WhenConfig::BelowMedian {
            below_median_percent: 10.0,
            median_period: MedianPeriod::default(),
        };
        assert!(below_median.should_fetch_quotes());
    }

    #[test]
    fn should_fetch_quotes_gain_above() {
        let gain_above = WhenConfig::GainAbove {
            gain_above_percent: 10.0,
        };
        assert!(!gain_above.should_fetch_quotes());
    }

    #[test]
    fn should_fetch_quotes_never() {
        let never = WhenConfig::Never { never: true };
        assert!(!never.should_fetch_quotes());
    }
}
