// SPDX-License-Identifier: GPL-3.0-only
//! Rules for importing a settings file (data/ImportRules.kt): it may only make privacy stricter.

/// A privacy switch that is on now stays on; a file can only turn it on.
pub fn keep_on(current: bool, incoming: bool) -> bool {
    current || incoming
}

/// The stricter of `current` and `incoming`, where `order` runs from least to most private. A
/// value that isn't in `order` never wins over the current one.
pub fn stricter_of<T: PartialEq + Clone>(current: &T, incoming: &T, order: &[T]) -> T {
    let now = order.iter().position(|x| x == current).map(|i| i as i64).unwrap_or(-1);
    let Some(next) = order.iter().position(|x| x == incoming) else { return current.clone() };
    if next as i64 > now { incoming.clone() } else { current.clone() }
}

#[cfg(test)]
mod tests {
    //! ImportRulesTest.kt.
    use super::*;

    const ORDER: [&str; 3] = ["ALL", "NO_LOCATION", "NONE"];

    #[test]
    fn switch_that_is_on_stays_on() {
        assert!(keep_on(true, false));
        assert!(keep_on(true, true));
    }

    #[test]
    fn file_can_turn_switch_on() {
        assert!(keep_on(false, true));
        assert!(!keep_on(false, false));
    }

    #[test]
    fn metadata_only_moves_towards_private() {
        assert_eq!(stricter_of(&"NO_LOCATION", &"ALL", &ORDER), "NO_LOCATION");
        assert_eq!(stricter_of(&"NONE", &"NO_LOCATION", &ORDER), "NONE");
        assert_eq!(stricter_of(&"NO_LOCATION", &"NONE", &ORDER), "NONE");
        assert_eq!(stricter_of(&"ALL", &"NO_LOCATION", &ORDER), "NO_LOCATION");
        assert_eq!(stricter_of(&"ALL", &"ALL", &ORDER), "ALL");
    }

    #[test]
    fn unknown_incoming_value_is_ignored() {
        assert_eq!(stricter_of(&"ALL", &"SOMETHING", &ORDER), "ALL");
    }
}
