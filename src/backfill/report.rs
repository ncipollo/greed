use crate::asset::AssetSymbol;
use chrono::{DateTime, Utc};
use std::fmt::{Display, Formatter};
use std::ops::Range;
use std::time::Duration;

/// A window whose bars couldn't be fetched. It isn't marked covered, so a later backfill
/// asks for it again.
#[derive(Clone, Debug, PartialEq)]
pub struct FailedWindow {
    pub window: Range<DateTime<Utc>>,
    pub error: String,
}

/// What a backfill fetched and saved for one symbol.
#[derive(Clone, Debug, PartialEq)]
pub struct SymbolReport {
    pub symbol: AssetSymbol,
    pub windows: usize,
    pub bars_fetched: usize,
    pub bars_inserted: usize,
    /// True when the database already covered the whole range.
    pub already_complete: bool,
    pub failures: Vec<FailedWindow>,
}

impl SymbolReport {
    pub fn new(symbol: AssetSymbol) -> Self {
        Self {
            symbol,
            already_complete: false,
            windows: 0,
            bars_fetched: 0,
            bars_inserted: 0,
            failures: Vec::new(),
        }
    }

    pub fn record_window(&mut self, fetched: usize, inserted: usize) {
        self.windows += 1;
        self.bars_fetched += fetched;
        self.bars_inserted += inserted;
    }

    pub fn record_failure(&mut self, window: Range<DateTime<Utc>>, error: String) {
        self.failures.push(FailedWindow { window, error });
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackfillReport {
    pub range: Range<DateTime<Utc>>,
    pub symbols: Vec<SymbolReport>,
    /// How long the fetching took.
    pub elapsed: Duration,
}

impl BackfillReport {
    pub fn total_inserted(&self) -> usize {
        self.symbols.iter().map(|s| s.bars_inserted).sum()
    }

    /// One request is made per window, whether or not it succeeds.
    pub fn requests_made(&self) -> usize {
        self.symbols.iter().map(|s| s.windows).sum::<usize>() + self.failed_windows()
    }

    pub fn failed_windows(&self) -> usize {
        self.symbols.iter().map(|s| s.failures.len()).sum()
    }

    /// One line per window that couldn't be fetched.
    pub fn failure_lines(&self) -> Vec<String> {
        let format = "%Y-%m-%d %H:%M UTC";
        self.symbols
            .iter()
            .flat_map(|s| {
                s.failures.iter().map(move |f| {
                    format!(
                        "{} {} to {}: {}",
                        s.symbol.symbol,
                        f.window.start.format(format),
                        f.window.end.format(format),
                        f.error
                    )
                })
            })
            .collect()
    }
}

impl Display for BackfillReport {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let format = "%Y-%m-%d %H:%M UTC";
        writeln!(
            f,
            "Backfilled {} to {}",
            self.range.start.format(format),
            self.range.end.format(format)
        )?;
        for symbol in &self.symbols {
            if symbol.already_complete {
                writeln!(f, "  {}: already complete, skipped", symbol.symbol.symbol)?;
                continue;
            }
            writeln!(
                f,
                "  {}: {} bars fetched, {} new, {} windows",
                symbol.symbol.symbol, symbol.bars_fetched, symbol.bars_inserted, symbol.windows
            )?;
        }
        write!(
            f,
            "Saved {} new bars from {} requests in {:.1}s",
            self.total_inserted(),
            self.requests_made(),
            self.elapsed.as_secs_f64()
        )?;
        if self.failed_windows() > 0 {
            write!(
                f,
                "\n{} window(s) failed; run the backfill again to fetch them:",
                self.failed_windows()
            )?;
            for line in self.failure_lines() {
                write!(f, "\n  {line}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn record_window_accumulates() {
        let mut report = SymbolReport::new(AssetSymbol::new("VTI"));

        report.record_window(10, 4);
        report.record_window(5, 5);

        assert_eq!(report.windows, 2);
        assert_eq!(report.bars_fetched, 15);
        assert_eq!(report.bars_inserted, 9);
    }

    #[test]
    fn display_lists_failed_windows() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
        let mut vti = SymbolReport::new(AssetSymbol::new("VTI"));
        vti.record_failure(start..end, "connection dropped".to_string());
        let report = BackfillReport {
            range: start..end,
            symbols: vec![vti],
            elapsed: Duration::ZERO,
        };

        let text = report.to_string();

        assert_eq!(report.requests_made(), 1);
        assert!(text.contains("1 window(s) failed"), "{text}");
        assert!(
            text.contains("VTI 2026-01-01 00:00 UTC to 2026-02-01 00:00 UTC: connection dropped"),
            "{text}"
        );
    }

    #[test]
    fn display_marks_complete_symbols_as_skipped() {
        let mut vti = SymbolReport::new(AssetSymbol::new("VTI"));
        vti.already_complete = true;
        let report = BackfillReport {
            range: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
                ..Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
            symbols: vec![vti],
            elapsed: Duration::ZERO,
        };

        assert!(report
            .to_string()
            .contains("VTI: already complete, skipped"));
    }

    #[test]
    fn display_lists_each_symbol_and_the_total() {
        let mut vti = SymbolReport::new(AssetSymbol::new("VTI"));
        vti.record_window(10, 4);
        let mut spy = SymbolReport::new(AssetSymbol::new("SPY"));
        spy.record_window(3, 3);
        let report = BackfillReport {
            range: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()
                ..Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
            symbols: vec![vti, spy],
            elapsed: Duration::from_millis(2500),
        };

        let text = report.to_string();

        assert_eq!(
            text,
            "Backfilled 2026-01-01 00:00 UTC to 2026-02-01 00:00 UTC\n\
             \x20 VTI: 10 bars fetched, 4 new, 1 windows\n\
             \x20 SPY: 3 bars fetched, 3 new, 1 windows\n\
             Saved 7 new bars from 2 requests in 2.5s"
        );
    }
}
