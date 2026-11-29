use crate::db::orders::OrderRecord;
use crate::statistics::median;
use serde::Serialize;
use std::collections::BTreeMap;

/// Mean and median slippage, in basis points, over `orders` orders. Positive means fills were
/// worse than the quote seen at submission; the median is shown beside the mean because a single
/// bad fill can drag the mean a long way.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SlippageStats {
    pub orders: usize,
    pub mean_bps: f64,
    pub median_bps: f64,
}

impl SlippageStats {
    /// `None` when there are no values to summarize.
    fn from_values(values: &[f64]) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        Some(Self {
            orders: values.len(),
            mean_bps: values.iter().sum::<f64>() / values.len() as f64,
            median_bps: median(values.to_vec())?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SymbolSlippage {
    pub symbol: String,
    #[serde(flatten)]
    pub stats: SlippageStats,
}

/// Slippage across recorded orders, overall and per symbol. Only orders with a calculated
/// slippage count; the rest, such as orders that never filled or are still in flight, are tallied
/// in `excluded_orders` so the figures are not mistaken for every order.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SlippageReport {
    /// `None` when no order in range has a calculated slippage.
    pub overall: Option<SlippageStats>,
    /// One entry per symbol with at least one calculated slippage, ordered by symbol.
    pub by_symbol: Vec<SymbolSlippage>,
    pub excluded_orders: usize,
}

impl SlippageReport {
    pub fn from_records(records: &[OrderRecord]) -> Self {
        let mut by_symbol: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
        let mut all = Vec::new();
        let mut excluded_orders = 0;
        for record in records {
            match record.slippage_bps {
                Some(slippage) => {
                    by_symbol.entry(&record.symbol).or_default().push(slippage);
                    all.push(slippage);
                }
                None => excluded_orders += 1,
            }
        }
        Self {
            overall: SlippageStats::from_values(&all),
            by_symbol: by_symbol
                .into_iter()
                .filter_map(|(symbol, values)| {
                    Some(SymbolSlippage {
                        symbol: symbol.to_string(),
                        stats: SlippageStats::from_values(&values)?,
                    })
                })
                .collect(),
            excluded_orders,
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::asset::AssetSymbol;
    use crate::platform::order::Order;

    fn record(symbol: &str, slippage: Option<f64>) -> OrderRecord {
        let order = Order {
            symbol: AssetSymbol::new(symbol),
            ..Default::default()
        };
        OrderRecord {
            slippage_bps: slippage,
            ..OrderRecord::new(&order, Some(100.0), false)
        }
    }

    #[test]
    fn no_records_gives_an_empty_report() {
        let report = SlippageReport::from_records(&[]);

        assert_eq!(report, SlippageReport::default());
        assert_eq!(report.overall, None);
    }

    #[test]
    fn reports_mean_and_median_overall_and_per_symbol() {
        let records = vec![
            record("VTI", Some(2.0)),
            record("VTI", Some(4.0)),
            record("VTI", Some(30.0)),
            record("AAPL", Some(-6.0)),
            record("AAPL", Some(10.0)),
        ];

        let report = SlippageReport::from_records(&records);

        let overall = report.overall.expect("overall should be present");
        assert_eq!(overall.orders, 5);
        assert!((overall.mean_bps - 8.0).abs() < 1e-9);
        assert!((overall.median_bps - 4.0).abs() < 1e-9);
        let symbols: Vec<_> = report.by_symbol.iter().map(|s| s.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["AAPL", "VTI"]);
        let aapl = &report.by_symbol[0].stats;
        assert_eq!(aapl.orders, 2);
        assert!((aapl.mean_bps - 2.0).abs() < 1e-9);
        assert!((aapl.median_bps - 2.0).abs() < 1e-9);
        let vti = &report.by_symbol[1].stats;
        assert_eq!(vti.orders, 3);
        assert!((vti.mean_bps - 12.0).abs() < 1e-9);
        assert!((vti.median_bps - 4.0).abs() < 1e-9);
    }

    #[test]
    fn a_single_order_has_equal_mean_and_median() {
        let report = SlippageReport::from_records(&[record("VTI", Some(7.5))]);

        let stats = &report.by_symbol[0].stats;
        assert_eq!(stats.orders, 1);
        assert_eq!(stats.mean_bps, 7.5);
        assert_eq!(stats.median_bps, 7.5);
    }

    #[test]
    fn orders_without_slippage_are_counted_but_left_out_of_the_figures() {
        let records = vec![
            record("VTI", Some(10.0)),
            record("VTI", None),
            record("AAPL", None),
        ];

        let report = SlippageReport::from_records(&records);

        assert_eq!(report.excluded_orders, 2);
        assert_eq!(report.overall.expect("overall").orders, 1);
        assert_eq!(report.by_symbol.len(), 1);
        assert_eq!(report.by_symbol[0].symbol, "VTI");
    }

    #[test]
    fn only_unfilled_orders_leave_no_figures() {
        let report = SlippageReport::from_records(&[record("VTI", None)]);

        assert_eq!(report.overall, None);
        assert!(report.by_symbol.is_empty());
        assert_eq!(report.excluded_orders, 1);
    }

    #[test]
    fn serializes_symbol_stats_flat() {
        let report = SlippageReport::from_records(&[record("VTI", Some(3.0))]);

        let json = serde_json::to_value(&report).unwrap();

        assert_eq!(
            json,
            serde_json::json!({
                "overall": {"orders": 1, "mean_bps": 3.0, "median_bps": 3.0},
                "by_symbol": [
                    {"symbol": "VTI", "orders": 1, "mean_bps": 3.0, "median_bps": 3.0}
                ],
                "excluded_orders": 0
            })
        );
    }
}
