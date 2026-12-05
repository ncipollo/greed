use crate::asset::AssetSymbol;
use crate::tactic::state::TacticState;
use itertools::Itertools;

/// Held symbols no tactic is configured for, in symbol order. The order matters because buy
/// rules hand out cash to targets one after another.
pub fn filter_assets_not_in_config(state: &TacticState) -> Vec<AssetSymbol> {
    state
        .positions
        .keys()
        .filter(|asset| !state.all_assets.contains(*asset))
        .cloned()
        .sorted()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::position::Position;
    use std::collections::HashMap;

    #[test]
    fn test_filter_assets_not_in_config() {
        // Setup test data
        let spy = AssetSymbol::new("SPY");
        let vti = AssetSymbol::new("VTI");
        let qqq = AssetSymbol::new("QQQ");
        let bond = AssetSymbol::new("BOND"); // This will be a "rogue" position not in config

        let mut positions = HashMap::new();
        positions.insert(spy.clone(), Position::fixture(spy.clone()));
        positions.insert(bond.clone(), Position::fixture(bond.clone())); // Position not in config

        let all_assets = vec![spy.clone(), vti.clone(), qqq.clone()]; // Config doesn't include BOND

        let state = TacticState {
            positions,
            all_assets,
            ..TacticState::default()
        };

        // Run the function
        let result = filter_assets_not_in_config(&state);

        // Create expected vector and assert
        let expected = vec![bond];
        assert_eq!(expected, result);
    }

    #[test]
    fn other_positions_are_returned_in_symbol_order() {
        let symbols = ["TSLA", "AAPL", "MSFT", "BOND", "ZM", "NVDA"];
        let positions = symbols
            .iter()
            .map(|s| (AssetSymbol::new(s), Position::fixture(AssetSymbol::new(s))))
            .collect();
        let state = TacticState {
            positions,
            ..TacticState::default()
        };

        let result: Vec<String> = filter_assets_not_in_config(&state)
            .into_iter()
            .map(|s| s.symbol)
            .collect();

        assert_eq!(result, ["AAPL", "BOND", "MSFT", "NVDA", "TSLA", "ZM"]);
    }
}
