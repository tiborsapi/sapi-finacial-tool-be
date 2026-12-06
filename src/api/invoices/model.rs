//! Invoice domain types shared by validation, persistence and the HTTP layer.

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::FromRow;
use uuid::Uuid;

/// A stored value that does not belong to the expected set of names.
#[derive(Debug, thiserror::Error)]
#[error("unknown value: {0}")]
pub struct UnknownValue(String);

/// Who issued the invoice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// The user issued the invoice to a partner.
    Issued,
    /// A partner issued the invoice to the user.
    Received,
}

impl Direction {
    pub const NAMES: &'static str = "issued or received";

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "issued" => Some(Self::Issued),
            "received" => Some(Self::Received),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issued => "issued",
            Self::Received => "received",
        }
    }
}

impl TryFrom<String> for Direction {
    type Error = UnknownValue;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or(UnknownValue(value))
    }
}

/// Lifecycle status of an invoice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InvoiceStatus {
    Open,
    Paid,
    Cancelled,
}

impl InvoiceStatus {
    pub const NAMES: &'static str = "open, paid, or cancelled";

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "paid" => Some(Self::Paid),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Paid => "paid",
            Self::Cancelled => "cancelled",
        }
    }

    /// Open invoices can be settled or cancelled; settled and cancelled
    /// invoices keep their status (their other fields may still be corrected).
    pub fn can_change_to(self, next: Self) -> bool {
        self == next || self == Self::Open
    }
}

impl TryFrom<String> for InvoiceStatus {
    type Error = UnknownValue;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or(UnknownValue(value))
    }
}

/// Status together with the data that only some statuses carry, so that a
/// paid invoice always has a payment date and no other invoice has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settlement {
    Open,
    Paid { on: NaiveDate },
    Cancelled,
}

impl Settlement {
    pub fn status(self) -> InvoiceStatus {
        match self {
            Self::Open => InvoiceStatus::Open,
            Self::Paid { .. } => InvoiceStatus::Paid,
            Self::Cancelled => InvoiceStatus::Cancelled,
        }
    }

    pub fn paid_on(self) -> Option<NaiveDate> {
        match self {
            Self::Paid { on } => Some(on),
            Self::Open | Self::Cancelled => None,
        }
    }
}

/// A validated invoice, ready to be stored.
#[derive(Debug, PartialEq, Eq)]
pub struct InvoiceDraft {
    pub invoice_number: String,
    pub direction: Direction,
    pub partner_name: String,
    pub amount_cents: i64,
    pub issue_date: NaiveDate,
    pub due_date: NaiveDate,
    pub settlement: Settlement,
    pub description: Option<String>,
    pub income_id: Option<Uuid>,
}

/// An invoice as stored and returned by the API.
#[derive(Debug, Serialize, FromRow)]
pub struct Invoice {
    pub id: Uuid,
    pub invoice_number: String,
    #[sqlx(try_from = "String")]
    pub direction: Direction,
    pub partner_name: String,
    pub amount_cents: i64,
    pub issue_date: NaiveDate,
    pub due_date: NaiveDate,
    #[sqlx(try_from = "String")]
    pub status: InvoiceStatus,
    pub paid_on: Option<NaiveDate>,
    pub description: Option<String>,
    pub income_id: Option<Uuid>,
    #[sqlx(skip)]
    pub is_overdue: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Column list matching [`Invoice`], for `SELECT` and `RETURNING` clauses.
pub const INVOICE_COLUMNS: &str =
    "id, invoice_number, direction, partner_name, amount_cents, issue_date, \
     due_date, status, paid_on, description, income_id, created_at, updated_at";

impl Invoice {
    pub fn with_overdue_flag(mut self, today: NaiveDate) -> Self {
        self.is_overdue = is_overdue(self.status, self.due_date, today);
        self
    }
}

/// An open invoice whose due date has passed is overdue. Paid and cancelled
/// invoices are never overdue. The SQL filter in the listing uses the same rule.
pub fn is_overdue(status: InvoiceStatus, due_date: NaiveDate, today: NaiveDate) -> bool {
    status == InvoiceStatus::Open && due_date < today
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn parses_and_prints_every_direction() {
        for direction in [Direction::Issued, Direction::Received] {
            assert_eq!(Direction::parse(direction.as_str()), Some(direction));
            assert_eq!(
                Direction::try_from(direction.as_str().to_owned()).unwrap(),
                direction
            );
        }
        assert_eq!(Direction::parse("Issued"), None);
        let error = Direction::try_from("outgoing".to_owned()).unwrap_err();
        assert_eq!(error.to_string(), "unknown value: outgoing");
    }

    #[test]
    fn parses_and_prints_every_status() {
        for status in [
            InvoiceStatus::Open,
            InvoiceStatus::Paid,
            InvoiceStatus::Cancelled,
        ] {
            assert_eq!(InvoiceStatus::parse(status.as_str()), Some(status));
            assert_eq!(
                InvoiceStatus::try_from(status.as_str().to_owned()).unwrap(),
                status
            );
        }
        assert!(InvoiceStatus::try_from("late".to_owned()).is_err());
    }

    // UT-06
    #[test]
    fn allows_only_supported_status_transitions() {
        use InvoiceStatus::{Cancelled, Open, Paid};
        let allowed = [
            (Open, Open),
            (Open, Paid),
            (Open, Cancelled),
            (Paid, Paid),
            (Cancelled, Cancelled),
        ];
        let forbidden = [
            (Paid, Open),
            (Paid, Cancelled),
            (Cancelled, Open),
            (Cancelled, Paid),
        ];
        for (from, to) in allowed {
            assert!(from.can_change_to(to), "{from:?} -> {to:?}");
        }
        for (from, to) in forbidden {
            assert!(!from.can_change_to(to), "{from:?} -> {to:?}");
        }
    }

    #[test]
    fn settlement_carries_payment_date_only_when_paid() {
        let on = date(2026, 12, 6);
        assert_eq!(Settlement::Open.status(), InvoiceStatus::Open);
        assert_eq!(Settlement::Open.paid_on(), None);
        assert_eq!(Settlement::Paid { on }.status(), InvoiceStatus::Paid);
        assert_eq!(Settlement::Paid { on }.paid_on(), Some(on));
        assert_eq!(Settlement::Cancelled.status(), InvoiceStatus::Cancelled);
        assert_eq!(Settlement::Cancelled.paid_on(), None);
    }

    // UT-07
    #[test]
    fn marks_only_open_invoices_past_due_as_overdue() {
        let today = date(2026, 12, 6);
        let long_ago = date(2026, 1, 1);
        assert!(is_overdue(InvoiceStatus::Open, date(2026, 12, 5), today));
        assert!(!is_overdue(InvoiceStatus::Open, today, today));
        assert!(!is_overdue(InvoiceStatus::Open, date(2026, 12, 7), today));
        assert!(!is_overdue(InvoiceStatus::Paid, long_ago, today));
        assert!(!is_overdue(InvoiceStatus::Cancelled, long_ago, today));
    }
}
