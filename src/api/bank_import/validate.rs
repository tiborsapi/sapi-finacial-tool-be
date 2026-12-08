//! Validation of what the browser sends. The browser is trusted with reading the
//! PDF, never with what reaches the database: every field is checked here, and
//! one bad row rejects the whole import.

use chrono::{DateTime, Duration, Utc};

use super::catalog::{app_category, is_learnable};
use super::{BankError, DepositInput, DepositKind, ImportRequest, LearnedInput};

pub const MAX_ROWS: usize = 5000;
pub const MAX_NAME: usize = 120;
pub const MAX_NOTE: usize = 500;
pub const MAX_REF: usize = 64;
pub const MAX_FILE_NAME: usize = 255;
pub const MAX_KEY: usize = 200;
pub const MAX_ACCOUNT: usize = 64;
/// How long an import can be reverted.
pub const REVERT_DAYS: i64 = 30;

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn row_error(index: usize, message: &str) -> BankError {
    BankError::invalid(format!("Row {}: {message}", index + 1))
}

/// Trims text fields and checks every rule. Returns the cleaned request.
pub fn validate_import(mut req: ImportRequest) -> Result<ImportRequest, BankError> {
    req.file_name = req.file_name.trim().to_owned();
    if req.file_name.is_empty() || chars(&req.file_name) > MAX_FILE_NAME {
        return Err(BankError::invalid(
            "File name must contain between 1 and 255 characters",
        ));
    }
    if req.rows.is_empty() {
        return Err(BankError::invalid("Nothing to import"));
    }
    if req.rows.len() > MAX_ROWS {
        return Err(BankError::invalid("An import can hold at most 5000 rows"));
    }
    if let (Some(from), Some(to)) = (req.period_from, req.period_to) {
        if from > to {
            return Err(BankError::invalid(
                "The statement period ends before it starts",
            ));
        }
    }
    let counts = [
        req.rows_read,
        req.left_out,
        req.already_present,
        req.days_checked,
        req.days_mismatched,
    ];
    if counts.iter().any(|&n| n < 0) {
        return Err(BankError::invalid("Counts cannot be negative"));
    }
    if req.days_mismatched > req.days_checked {
        return Err(BankError::invalid("More days mismatched than were checked"));
    }

    for (i, row) in req.rows.iter_mut().enumerate() {
        row.name = row.name.trim().to_owned();
        row.note = row
            .note
            .take()
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty());
        row.bank_ref = row
            .bank_ref
            .take()
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty());
        if row.amount_cents <= 0 {
            return Err(row_error(i, "amount must be greater than zero"));
        }
        if row.name.is_empty() || chars(&row.name) > MAX_NAME {
            return Err(row_error(
                i,
                "name must contain between 1 and 120 characters",
            ));
        }
        if row.note.as_deref().is_some_and(|n| chars(n) > MAX_NOTE) {
            return Err(row_error(i, "note must be at most 500 characters"));
        }
        if row.bank_ref.as_deref().is_some_and(|r| chars(r) > MAX_REF) {
            return Err(row_error(i, "bank reference must be at most 64 characters"));
        }
        if app_category(row.direction, &row.bank_category).is_none() {
            return Err(row_error(i, "choose a valid category for this direction"));
        }
    }
    let mut refs: Vec<&str> = req
        .rows
        .iter()
        .filter_map(|r| r.bank_ref.as_deref())
        .collect();
    refs.sort_unstable();
    if refs.windows(2).any(|w| w[0] == w[1]) {
        return Err(BankError::invalid(
            "The same bank reference appears twice in this import",
        ));
    }

    for learned in &req.learned {
        validate_learned(learned)?;
    }
    for deposit in &req.deposits {
        validate_deposit(deposit)?;
    }
    for rename in &mut req.renames {
        rename.name = rename.name.trim().to_owned();
        if rename.name.is_empty() || chars(&rename.name) > MAX_NAME {
            return Err(BankError::invalid(
                "A new name must contain between 1 and 120 characters",
            ));
        }
    }
    Ok(req)
}

/// A remembered choice: the browser builds the key, so check its shape.
pub fn validate_learned(learned: &LearnedInput) -> Result<(), BankError> {
    let prefix = format!("{}=", learned.direction.as_str());
    let rest = learned.key.strip_prefix(&prefix).unwrap_or("");
    if rest.trim().is_empty() || chars(&learned.key) > MAX_KEY || rest != rest.trim() {
        return Err(BankError::invalid("A remembered choice has an invalid key"));
    }
    if !is_learnable(learned.direction, &learned.bank_category) {
        return Err(BankError::invalid(
            "A remembered choice has an invalid category",
        ));
    }
    Ok(())
}

fn validate_deposit(deposit: &DepositInput) -> Result<(), BankError> {
    let account = deposit.account.trim();
    if account.is_empty()
        || chars(account) > MAX_ACCOUNT
        || !account.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return Err(BankError::invalid(
            "A deposit has an invalid account number",
        ));
    }
    if matches!(deposit.kind, DepositKind::Open | DepositKind::Principal)
        && deposit.amount_cents.unwrap_or(0) <= 0
    {
        return Err(BankError::invalid(
            "A deposit opening needs an amount greater than zero",
        ));
    }
    Ok(())
}

/// The last moment an import made at `imported_at` can be reverted.
pub fn revert_deadline(imported_at: DateTime<Utc>) -> DateTime<Utc> {
    imported_at + Duration::days(REVERT_DAYS)
}

pub fn can_revert(imported_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now <= revert_deadline(imported_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::bank_import::{Direction, ImportRow, RenameInput};
    use chrono::NaiveDate;
    use uuid::Uuid;

    fn row() -> ImportRow {
        ImportRow {
            direction: Direction::Out,
            received_on: NaiveDate::from_ymd_opt(2026, 1, 5).unwrap(),
            amount_cents: 1000,
            name: "Example Shop".into(),
            note: None,
            bank_category: "groceries".into(),
            bank_ref: Some("R1".into()),
        }
    }

    fn request() -> ImportRequest {
        ImportRequest {
            file_name: "statement.pdf".into(),
            period_from: None,
            period_to: None,
            rows_read: 1,
            left_out: 0,
            already_present: 0,
            days_checked: 1,
            days_mismatched: 0,
            rows: vec![row()],
            learned: vec![],
            deposits: vec![],
            renames: vec![],
        }
    }

    fn with_row(f: impl FnOnce(&mut ImportRow)) -> Result<ImportRequest, BankError> {
        let mut req = request();
        f(&mut req.rows[0]);
        validate_import(req)
    }

    #[test]
    fn accepts_a_valid_import_and_trims_text() {
        let ok = with_row(|r| {
            r.name = "  Example Shop  ".into();
            r.note = Some("   ".into());
            r.bank_ref = Some(" R1 ".into());
        })
        .unwrap();
        assert_eq!(ok.rows[0].name, "Example Shop");
        assert_eq!(ok.rows[0].note, None);
        assert_eq!(ok.rows[0].bank_ref.as_deref(), Some("R1"));
    }

    #[test]
    fn rejects_bad_rows_and_names_the_row() {
        type Change = Box<dyn FnOnce(&mut ImportRow)>;
        let bad: Vec<Change> = vec![
            Box::new(|r| r.amount_cents = 0),
            Box::new(|r| r.amount_cents = -5),
            Box::new(|r| r.name = "  ".into()),
            Box::new(|r| r.name = "é".repeat(121)),
            Box::new(|r| r.note = Some("n".repeat(501))),
            Box::new(|r| r.bank_ref = Some("r".repeat(65))),
            Box::new(|r| r.bank_category = "salary".into()),
            Box::new(|r| r.bank_category = "__skip".into()),
            Box::new(|r| r.bank_category = "Food".into()),
        ];
        for change in bad {
            let error = with_row(change).unwrap_err();
            assert_eq!(error.status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
            assert!(error.message.starts_with("Row 1:"), "{}", error.message);
        }
    }

    #[test]
    fn length_limits_count_characters_not_bytes() {
        assert!(with_row(|r| {
            r.name = "é".repeat(120);
            r.note = Some("é".repeat(500));
            r.bank_ref = Some("x".repeat(64));
        })
        .is_ok());
    }

    #[test]
    fn rejects_empty_oversized_and_inconsistent_imports() {
        let mut empty = request();
        empty.rows.clear();
        assert_eq!(
            validate_import(empty).unwrap_err().message,
            "Nothing to import"
        );

        let mut too_many = request();
        too_many.rows = (0..=MAX_ROWS)
            .map(|i| ImportRow {
                bank_ref: Some(format!("R{i}")),
                ..row()
            })
            .collect();
        assert!(validate_import(too_many).is_err());

        let mut at_limit = request();
        at_limit.rows = (0..MAX_ROWS)
            .map(|i| ImportRow {
                bank_ref: Some(format!("R{i}")),
                ..row()
            })
            .collect();
        assert!(validate_import(at_limit).is_ok());

        let mut twice = request();
        twice.rows.push(row());
        assert!(validate_import(twice).is_err());

        let mut no_file = request();
        no_file.file_name = "  ".into();
        assert!(validate_import(no_file).is_err());

        let mut backwards = request();
        backwards.period_from = NaiveDate::from_ymd_opt(2026, 2, 1);
        backwards.period_to = NaiveDate::from_ymd_opt(2026, 1, 1);
        assert!(validate_import(backwards).is_err());

        let mut negative = request();
        negative.left_out = -1;
        assert!(validate_import(negative).is_err());

        let mut more_bad_days = request();
        more_bad_days.days_mismatched = 2;
        assert!(validate_import(more_bad_days).is_err());
    }

    #[test]
    fn rows_without_reference_may_repeat() {
        let mut req = request();
        req.rows[0].bank_ref = None;
        req.rows.push(ImportRow {
            bank_ref: None,
            ..row()
        });
        assert!(validate_import(req).is_ok());
    }

    #[test]
    fn checks_remembered_choices() {
        let learned = |key: &str, direction, cat: &str| LearnedInput {
            key: key.into(),
            direction,
            bank_category: cat.into(),
        };
        assert!(validate_learned(&learned("in=POPESCU MARIA", Direction::In, "lesson")).is_ok());
        assert!(validate_learned(&learned("in=POPESCU ION", Direction::In, "__skip")).is_ok());
        for bad in [
            learned("out=POPESCU MARIA", Direction::In, "lesson"),
            learned("in=", Direction::In, "lesson"),
            learned("in= X", Direction::In, "lesson"),
            learned("in:POPESCU", Direction::In, "lesson"),
            learned("in=X", Direction::In, "groceries"),
            learned(&format!("in={}", "X".repeat(200)), Direction::In, "lesson"),
        ] {
            assert!(validate_learned(&bad).is_err(), "{}", bad.key);
        }
    }

    #[test]
    fn checks_deposits_and_renames() {
        let deposit = |account: &str, kind, amount| DepositInput {
            account: account.into(),
            kind,
            amount_cents: amount,
            date: None,
        };
        let with = |d: DepositInput| {
            validate_import(ImportRequest {
                deposits: vec![d],
                ..request()
            })
        };
        assert!(with(deposit("DEPA0001", DepositKind::Open, Some(100_000))).is_ok());
        assert!(with(deposit("DEPA0001", DepositKind::Close, None)).is_ok());
        assert!(with(deposit("DEPA0001", DepositKind::Open, None)).is_err());
        assert!(with(deposit("DEPA0001", DepositKind::Principal, Some(0))).is_err());
        assert!(with(deposit("DEP A", DepositKind::Cancel, None)).is_err());
        assert!(with(deposit("", DepositKind::Cancel, None)).is_err());

        let rename = |name: &str| ImportRequest {
            renames: vec![RenameInput {
                record_id: Uuid::nil(),
                direction: Direction::Out,
                name: name.into(),
            }],
            ..request()
        };
        assert_eq!(
            validate_import(rename(" New ")).unwrap().renames[0].name,
            "New"
        );
        assert!(validate_import(rename(" ")).is_err());
    }

    #[test]
    fn revert_is_allowed_for_exactly_30_days() {
        let imported = DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(can_revert(imported, imported + Duration::days(29)));
        assert!(can_revert(imported, imported + Duration::days(30)));
        assert!(!can_revert(
            imported,
            imported + Duration::days(30) + Duration::seconds(1)
        ));
        assert!(!can_revert(imported, imported + Duration::days(31)));
    }
}
