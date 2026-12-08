//! The bank categories (from the BT reading guide) and the app category each one
//! is saved under. The browser suggests a bank category; this list is the
//! authority on which ones exist and where they are stored.

use super::Direction;

/// "Don't import": moving the user's own money. Never stored on a record.
pub const SKIP: &str = "__skip";

pub struct BankCategory {
    pub id: &'static str,
    pub direction: Direction,
    /// Category of the income or expense record the row is saved as.
    pub app: &'static str,
}

const fn out(id: &'static str, app: &'static str) -> BankCategory {
    BankCategory {
        id,
        direction: Direction::Out,
        app,
    }
}

const fn inn(id: &'static str, app: &'static str) -> BankCategory {
    BankCategory {
        id,
        direction: Direction::In,
        app,
    }
}

pub const CATEGORIES: &[BankCategory] = &[
    out("groceries", "Food"),
    out("eating", "Food"),
    out("home", "Rent"),
    out("bills", "Utilities"),
    out("transport", "Transport"),
    out("health", "Health"),
    out("shopping", "Other"),
    out("subs", "Other"),
    out("fun", "Other"),
    out("education", "Other"),
    out("gifts", "Other"),
    out("travel", "Transport"),
    out("fuel", "Transport"),
    out("cash", "Other"),
    out("fees", "Other"),
    out("work", "Other"),
    out("other", "Other"),
    inn("salary", "Salary"),
    inn("freelance", "Freelance"),
    inn("lesson", "Other"),
    inn("gift", "Other"),
    inn("refund", "Other"),
    inn("invest", "Investments"),
    inn("other", "Other"),
];

/// The app category a bank category is saved under, if it exists for this direction.
pub fn app_category(direction: Direction, id: &str) -> Option<&'static str> {
    CATEGORIES
        .iter()
        .find(|c| c.direction == direction && c.id == id)
        .map(|c| c.app)
}

/// Valid as a remembered choice: a real category or "Don't import".
pub fn is_learnable(direction: Direction, id: &str) -> bool {
    id == SKIP || app_category(direction, id).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::records::Kind;
    use crate::api::{expenses::Expense, incomes::Income};

    #[test]
    fn every_bank_category_maps_to_an_app_category_of_its_kind() {
        for c in CATEGORIES {
            let allowed = match c.direction {
                Direction::In => Income::CATEGORIES,
                Direction::Out => Expense::CATEGORIES,
            };
            assert!(allowed.contains(&c.app), "{} -> {}", c.id, c.app);
        }
    }

    #[test]
    fn ids_are_unique_within_a_direction() {
        for c in CATEGORIES {
            let same = CATEGORIES
                .iter()
                .filter(|o| o.direction == c.direction && o.id == c.id)
                .count();
            assert_eq!(same, 1, "{}", c.id);
        }
    }

    #[test]
    fn the_guide_lists_17_out_and_7_in_categories() {
        let count = |d| CATEGORIES.iter().filter(|c| c.direction == d).count();
        assert_eq!(count(Direction::Out), 17);
        assert_eq!(count(Direction::In), 7);
    }

    #[test]
    fn maps_detailed_categories_onto_the_app_lists() {
        assert_eq!(app_category(Direction::Out, "groceries"), Some("Food"));
        assert_eq!(app_category(Direction::Out, "eating"), Some("Food"));
        assert_eq!(app_category(Direction::Out, "fuel"), Some("Transport"));
        assert_eq!(app_category(Direction::Out, "bills"), Some("Utilities"));
        assert_eq!(app_category(Direction::In, "invest"), Some("Investments"));
        assert_eq!(app_category(Direction::In, "lesson"), Some("Other"));
    }

    #[test]
    fn a_category_of_the_other_direction_or_skip_is_not_storable() {
        assert_eq!(app_category(Direction::In, "groceries"), None);
        assert_eq!(app_category(Direction::Out, "salary"), None);
        assert_eq!(app_category(Direction::Out, SKIP), None);
        assert_eq!(app_category(Direction::Out, "Groceries"), None);
    }

    #[test]
    fn skip_is_learnable_but_unknown_ids_are_not() {
        assert!(is_learnable(Direction::In, SKIP));
        assert!(is_learnable(Direction::Out, "fees"));
        assert!(!is_learnable(Direction::In, "fees"));
        assert!(!is_learnable(Direction::Out, ""));
    }
}
