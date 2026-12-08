//! Step 8 duplicate matching: which statement rows are already in the app.
//! Pure logic; the handler loads the candidate records.

use chrono::NaiveDate;
use serde::Serialize;
use uuid::Uuid;

use super::Direction;

/// A statement row as the browser read it.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub direction: Direction,
    pub received_on: NaiveDate,
    pub amount_cents: i64,
    pub name: String,
    pub bank_ref: Option<String>,
}

/// A record already in the app.
#[derive(Debug, Clone)]
pub struct Existing {
    pub id: Uuid,
    pub direction: Direction,
    pub received_on: NaiveDate,
    pub amount_cents: i64,
    pub name: String,
    pub bank_ref: Option<String>,
    /// Imported from a bank (true) or typed by hand (false).
    pub from_bank: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    /// Same bank reference: already imported.
    Ref,
    /// Same direction, date, amount and name as an earlier bank import.
    Same,
    /// Same direction, date and amount as an earlier bank import under another name.
    Renamed,
    /// Same direction, date and amount as an entry typed by hand: the user decides.
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Match {
    pub kind: MatchKind,
    pub record_id: Uuid,
}

/// One duplicate check: does this row match this existing entry?
type Check = dyn Fn(&Candidate, &Existing) -> bool;

/// Names are compared without case or extra spaces.
fn same_name(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_uppercase()
    };
    norm(a) == norm(b)
}

fn same_money(c: &Candidate, e: &Existing) -> bool {
    c.direction == e.direction && c.received_on == e.received_on && c.amount_cents == e.amount_cents
}

/// One result per row, in row order. Each existing entry matches at most one row,
/// and the checks run in the guide's order across all rows, so two real identical
/// purchases on one day stay unless the app already holds both.
pub fn match_rows(rows: &[Candidate], existing: &[Existing]) -> Vec<Option<Match>> {
    let mut result: Vec<Option<Match>> = vec![None; rows.len()];
    let mut used = vec![false; existing.len()];
    let checks: [(MatchKind, &Check); 4] = [
        (MatchKind::Ref, &|c, e| {
            c.bank_ref.is_some() && c.bank_ref == e.bank_ref && c.direction == e.direction
        }),
        (MatchKind::Same, &|c, e| {
            e.from_bank && same_money(c, e) && same_name(&c.name, &e.name)
        }),
        (MatchKind::Renamed, &|c, e| e.from_bank && same_money(c, e)),
        (MatchKind::Manual, &|c, e| !e.from_bank && same_money(c, e)),
    ];
    for (kind, check) in checks {
        for (i, row) in rows.iter().enumerate() {
            if result[i].is_some() {
                continue;
            }
            if let Some(j) = (0..existing.len()).find(|&j| !used[j] && check(row, &existing[j])) {
                used[j] = true;
                result[i] = Some(Match {
                    kind,
                    record_id: existing[j].id,
                });
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 1, d).unwrap()
    }

    fn row(name: &str, cents: i64, r: Option<&str>) -> Candidate {
        Candidate {
            direction: Direction::Out,
            received_on: day(5),
            amount_cents: cents,
            name: name.into(),
            bank_ref: r.map(Into::into),
        }
    }

    fn existing(n: u128, name: &str, cents: i64, r: Option<&str>, from_bank: bool) -> Existing {
        Existing {
            id: Uuid::from_u128(n),
            direction: Direction::Out,
            received_on: day(5),
            amount_cents: cents,
            name: name.into(),
            bank_ref: r.map(Into::into),
            from_bank,
        }
    }

    fn kinds(m: &[Option<Match>]) -> Vec<Option<MatchKind>> {
        m.iter().map(|x| x.as_ref().map(|x| x.kind)).collect()
    }

    #[test]
    fn nothing_in_the_app_means_nothing_matches() {
        assert_eq!(
            kinds(&match_rows(&[row("Shop", 100, Some("R1"))], &[])),
            vec![None]
        );
    }

    #[test]
    fn same_reference_is_already_imported_even_with_other_values() {
        let m = match_rows(
            &[row("Shop", 100, Some("R1"))],
            &[existing(1, "Other", 999, Some("R1"), true)],
        );
        assert_eq!(
            m,
            vec![Some(Match {
                kind: MatchKind::Ref,
                record_id: Uuid::from_u128(1)
            })]
        );
    }

    #[test]
    fn a_reference_of_the_other_direction_does_not_match() {
        let mut e = existing(1, "Shop", 100, Some("R1"), true);
        e.direction = Direction::In;
        assert_eq!(
            kinds(&match_rows(&[row("Shop", 100, Some("R1"))], &[e])),
            vec![None]
        );
    }

    #[test]
    fn same_values_and_name_ignore_case_and_spaces() {
        let m = match_rows(
            &[row("example  shop", 100, None)],
            &[existing(1, "Example Shop", 100, None, true)],
        );
        assert_eq!(kinds(&m), vec![Some(MatchKind::Same)]);
    }

    #[test]
    fn same_values_under_another_name_is_renamed() {
        let m = match_rows(
            &[row("New Name", 100, None)],
            &[existing(1, "Old Name", 100, None, true)],
        );
        assert_eq!(kinds(&m), vec![Some(MatchKind::Renamed)]);
    }

    #[test]
    fn a_hand_typed_entry_is_only_a_possible_duplicate() {
        let m = match_rows(
            &[row("Shop", 100, Some("R9"))],
            &[existing(1, "Shop", 100, None, false)],
        );
        assert_eq!(kinds(&m), vec![Some(MatchKind::Manual)]);
    }

    #[test]
    fn different_day_amount_or_direction_never_match() {
        let mut other_day = existing(1, "Shop", 100, None, true);
        other_day.received_on = day(6);
        let other_amount = existing(2, "Shop", 101, None, true);
        let mut other_dir = existing(3, "Shop", 100, None, true);
        other_dir.direction = Direction::In;
        assert_eq!(
            kinds(&match_rows(
                &[row("Shop", 100, None)],
                &[other_day, other_amount, other_dir]
            )),
            vec![None]
        );
    }

    #[test]
    fn two_identical_purchases_stay_when_the_app_has_only_one() {
        let rows = [row("Shop", 100, None), row("Shop", 100, None)];
        let m = match_rows(&rows, &[existing(1, "Shop", 100, None, true)]);
        assert_eq!(kinds(&m), vec![Some(MatchKind::Same), None]);
    }

    #[test]
    fn each_entry_matches_one_row_and_stronger_checks_go_first() {
        // Row 0 could take entry 1 by value, but row 1 owns it by reference.
        let rows = [row("Shop", 100, None), row("Shop", 100, Some("R1"))];
        let entries = [
            existing(1, "Shop", 100, Some("R1"), true),
            existing(2, "Shop", 100, None, false),
        ];
        let m = match_rows(&rows, &entries);
        assert_eq!(
            kinds(&m),
            vec![Some(MatchKind::Manual), Some(MatchKind::Ref)]
        );
        assert_eq!(m[0].as_ref().unwrap().record_id, Uuid::from_u128(2));
    }

    #[test]
    fn a_name_match_beats_a_value_only_match_for_the_same_entry() {
        let rows = [row("Other", 100, None), row("Shop", 100, None)];
        let m = match_rows(&rows, &[existing(1, "Shop", 100, None, true)]);
        assert_eq!(kinds(&m), vec![None, Some(MatchKind::Same)]);
    }
}
