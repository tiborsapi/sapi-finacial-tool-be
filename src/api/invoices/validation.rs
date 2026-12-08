//! Turns raw request data into validated values ("parse, don't validate"):
//! handlers only ever see an [`InvoiceDraft`] or a [`ListQuery`].

use chrono::NaiveDate;
use serde::Deserialize;
use uuid::Uuid;

use super::{
    error::ApiError,
    model::{Direction, InvoiceDraft, InvoiceStatus, Settlement},
};

const MAX_INVOICE_NUMBER_CHARS: usize = 50;
const MAX_PARTNER_NAME_CHARS: usize = 120;
const MAX_DESCRIPTION_CHARS: usize = 500;
const MAX_SEARCH_CHARS: usize = 120;
const DEFAULT_PAGE_SIZE: u32 = 10;
const MAX_PAGE_SIZE: u32 = 100;

/// Request body of `POST` and `PUT /api/invoices`.
#[derive(Debug, Deserialize)]
pub struct InvoiceInput {
    invoice_number: String,
    direction: String,
    partner_name: String,
    amount_cents: i64,
    issue_date: NaiveDate,
    due_date: NaiveDate,
    #[serde(default = "default_status")]
    status: String,
    paid_on: Option<NaiveDate>,
    description: Option<String>,
    income_id: Option<Uuid>,
}

fn default_status() -> String {
    InvoiceStatus::Open.as_str().to_owned()
}

/// Query string of `GET /api/invoices`.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct InvoiceFilters {
    page: u32,
    per_page: u32,
    q: Option<String>,
    direction: Option<String>,
    status: Option<String>,
    overdue: bool,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    sort_by: String,
    sort_order: String,
}

impl Default for InvoiceFilters {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: DEFAULT_PAGE_SIZE,
            q: None,
            direction: None,
            status: None,
            overdue: false,
            from: None,
            to: None,
            sort_by: "due_date".to_owned(),
            sort_order: "asc".to_owned(),
        }
    }
}

/// Validated listing parameters. `sort_column` and `sort_order` come from an
/// allowlist, so they are safe to place in the SQL text.
#[derive(Debug, PartialEq, Eq)]
pub struct ListQuery {
    pub page: u32,
    pub per_page: u32,
    pub search_pattern: Option<String>,
    pub direction: Option<Direction>,
    pub status: Option<InvoiceStatus>,
    pub overdue_only: bool,
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub sort_column: &'static str,
    pub sort_order: &'static str,
}

impl ListQuery {
    pub fn limit(&self) -> i64 {
        i64::from(self.per_page)
    }

    pub fn offset(&self) -> i64 {
        i64::from(self.page - 1) * self.limit()
    }
}

/// Trims the text and checks that it has between 1 and `max` characters
/// (characters, not bytes, matching PostgreSQL `VARCHAR(n)`).
fn required_text(value: &str, max: usize, field: &str) -> Result<String, ApiError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > max {
        return Err(ApiError::unprocessable(format!(
            "{field} must contain between 1 and {max} characters"
        )));
    }
    Ok(value.to_owned())
}

/// Treats a missing, empty or blank value as absent.
fn present(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn parse_direction(value: &str) -> Result<Direction, ApiError> {
    Direction::parse(value)
        .ok_or_else(|| ApiError::unprocessable(format!("Direction must be {}", Direction::NAMES)))
}

fn parse_status(value: &str) -> Result<InvoiceStatus, ApiError> {
    InvoiceStatus::parse(value)
        .ok_or_else(|| ApiError::unprocessable(format!("Status must be {}", InvoiceStatus::NAMES)))
}

fn settlement(
    status: InvoiceStatus,
    paid_on: Option<NaiveDate>,
    issue_date: NaiveDate,
) -> Result<Settlement, ApiError> {
    match (status, paid_on) {
        (InvoiceStatus::Paid, None) => Err(ApiError::unprocessable(
            "A paid invoice needs a payment date",
        )),
        (InvoiceStatus::Paid, Some(on)) if on < issue_date => Err(ApiError::unprocessable(
            "The payment date must be on or after the issue date",
        )),
        (InvoiceStatus::Paid, Some(on)) => Ok(Settlement::Paid { on }),
        (InvoiceStatus::Open | InvoiceStatus::Cancelled, Some(_)) => Err(ApiError::unprocessable(
            "Only a paid invoice can have a payment date",
        )),
        (InvoiceStatus::Open, None) => Ok(Settlement::Open),
        (InvoiceStatus::Cancelled, None) => Ok(Settlement::Cancelled),
    }
}

#[tracing::instrument(name = "invoices.validate_input", skip_all)]
pub fn validate_input(input: InvoiceInput) -> Result<InvoiceDraft, ApiError> {
    let invoice_number = required_text(
        &input.invoice_number,
        MAX_INVOICE_NUMBER_CHARS,
        "Invoice number",
    )?;
    let direction = parse_direction(input.direction.trim())?;
    let partner_name = required_text(&input.partner_name, MAX_PARTNER_NAME_CHARS, "Partner name")?;
    if input.amount_cents <= 0 {
        return Err(ApiError::unprocessable("Amount must be greater than zero"));
    }
    if input.due_date < input.issue_date {
        return Err(ApiError::unprocessable(
            "The due date must be on or after the issue date",
        ));
    }
    let status = parse_status(input.status.trim())?;
    let settlement = settlement(status, input.paid_on, input.issue_date)?;
    if input.income_id.is_some() && direction != Direction::Issued {
        return Err(ApiError::unprocessable(
            "Only an issued invoice can be linked to an income",
        ));
    }
    let description = present(input.description.as_deref()).map(str::to_owned);
    if description
        .as_ref()
        .is_some_and(|text| text.chars().count() > MAX_DESCRIPTION_CHARS)
    {
        return Err(ApiError::unprocessable(format!(
            "Description must be at most {MAX_DESCRIPTION_CHARS} characters"
        )));
    }

    Ok(InvoiceDraft {
        invoice_number,
        direction,
        partner_name,
        amount_cents: input.amount_cents,
        issue_date: input.issue_date,
        due_date: input.due_date,
        settlement,
        description,
        income_id: input.income_id,
    })
}

fn sort_column(sort_by: &str) -> Result<&'static str, ApiError> {
    match sort_by {
        "invoice_number" => Ok("invoice_number"),
        "partner_name" => Ok("partner_name"),
        "amount_cents" => Ok("amount_cents"),
        "issue_date" => Ok("issue_date"),
        "due_date" => Ok("due_date"),
        "status" => Ok("status"),
        _ => Err(ApiError::unprocessable(
            "Sort by invoice_number, partner_name, amount_cents, issue_date, due_date, or status",
        )),
    }
}

fn sort_order(sort_order: &str) -> Result<&'static str, ApiError> {
    match sort_order {
        "asc" => Ok("ASC"),
        "desc" => Ok("DESC"),
        _ => Err(ApiError::unprocessable("Sort order must be asc or desc")),
    }
}

#[tracing::instrument(name = "invoices.validate_filters", skip_all)]
pub fn validate_filters(filters: InvoiceFilters) -> Result<ListQuery, ApiError> {
    if filters.page == 0 {
        return Err(ApiError::unprocessable("Page must be at least 1"));
    }
    if filters.per_page == 0 || filters.per_page > MAX_PAGE_SIZE {
        return Err(ApiError::unprocessable(format!(
            "Page size must be between 1 and {MAX_PAGE_SIZE}"
        )));
    }
    let search = present(filters.q.as_deref());
    if search.is_some_and(|text| text.chars().count() > MAX_SEARCH_CHARS) {
        return Err(ApiError::unprocessable(format!(
            "Search must be at most {MAX_SEARCH_CHARS} characters"
        )));
    }
    if filters
        .from
        .zip(filters.to)
        .is_some_and(|(from, to)| from > to)
    {
        return Err(ApiError::unprocessable(
            "The start date must be on or before the end date",
        ));
    }

    Ok(ListQuery {
        page: filters.page,
        per_page: filters.per_page,
        search_pattern: search.map(|text| format!("%{text}%")),
        direction: present(filters.direction.as_deref())
            .map(parse_direction)
            .transpose()?,
        status: present(filters.status.as_deref())
            .map(parse_status)
            .transpose()?,
        overdue_only: filters.overdue,
        from: filters.from,
        to: filters.to,
        sort_column: sort_column(&filters.sort_by)?,
        sort_order: sort_order(&filters.sort_order)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn valid_input() -> InvoiceInput {
        InvoiceInput {
            invoice_number: "INV-2026-0042".to_owned(),
            direction: "issued".to_owned(),
            partner_name: "Acme Kft.".to_owned(),
            amount_cents: 150_000,
            issue_date: date(2026, 12, 1),
            due_date: date(2026, 12, 15),
            status: "open".to_owned(),
            paid_on: None,
            description: Some("Website maintenance".to_owned()),
            income_id: None,
        }
    }

    fn input_with(change: impl FnOnce(&mut InvoiceInput)) -> InvoiceInput {
        let mut input = valid_input();
        change(&mut input);
        input
    }

    fn rejection(input: InvoiceInput) -> String {
        let error = validate_input(input).expect_err("input should be rejected");
        assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
        error.message
    }

    // UT-01
    #[test]
    fn builds_a_normalized_draft_from_valid_input() {
        let draft = validate_input(input_with(|input| {
            input.invoice_number = "  INV-1  ".to_owned();
            input.direction = " received ".to_owned();
            input.partner_name = "  Acme Kft.  ".to_owned();
            input.description = Some("  Notes  ".to_owned());
        }))
        .unwrap();

        assert_eq!(
            draft,
            InvoiceDraft {
                invoice_number: "INV-1".to_owned(),
                direction: Direction::Received,
                partner_name: "Acme Kft.".to_owned(),
                amount_cents: 150_000,
                issue_date: date(2026, 12, 1),
                due_date: date(2026, 12, 15),
                settlement: Settlement::Open,
                description: Some("Notes".to_owned()),
                income_id: None,
            }
        );
    }

    #[test]
    fn turns_blank_descriptions_into_none() {
        let draft = validate_input(input_with(|input| {
            input.description = Some("   ".to_owned());
        }))
        .unwrap();
        assert_eq!(draft.description, None);
    }

    #[test]
    fn treats_a_missing_status_as_open() {
        let input: InvoiceInput = serde_json::from_value(serde_json::json!({
            "invoice_number": "INV-1",
            "direction": "received",
            "partner_name": "Utility Co.",
            "amount_cents": 1000,
            "issue_date": "2026-12-01",
            "due_date": "2026-12-31"
        }))
        .unwrap();
        assert_eq!(validate_input(input).unwrap().settlement, Settlement::Open);
    }

    /// Breaks one field of a valid input.
    type Breakage = fn(&mut InvoiceInput);

    // UT-02
    #[test]
    fn rejects_invalid_fields_with_a_specific_message() {
        let cases: [(Breakage, &str); 9] = [
            (|i| i.amount_cents = 0, "Amount must be greater than zero"),
            (|i| i.amount_cents = -1, "Amount must be greater than zero"),
            (
                |i| i.invoice_number = "   ".to_owned(),
                "Invoice number must contain between 1 and 50 characters",
            ),
            (
                |i| i.invoice_number = "x".repeat(51),
                "Invoice number must contain between 1 and 50 characters",
            ),
            (
                |i| i.partner_name = String::new(),
                "Partner name must contain between 1 and 120 characters",
            ),
            (
                |i| i.partner_name = "x".repeat(121),
                "Partner name must contain between 1 and 120 characters",
            ),
            (
                |i| i.description = Some("x".repeat(501)),
                "Description must be at most 500 characters",
            ),
            (
                |i| i.direction = "outgoing".to_owned(),
                "Direction must be issued or received",
            ),
            (
                |i| i.status = "pending".to_owned(),
                "Status must be open, paid, or cancelled",
            ),
        ];
        for (change, message) in cases {
            assert_eq!(rejection(input_with(change)), message);
        }
    }

    #[test]
    fn accepts_text_at_the_length_limits_counting_characters() {
        let draft = validate_input(input_with(|input| {
            input.invoice_number = "Ő".repeat(50);
            input.partner_name = "á".repeat(120);
            input.description = Some("é".repeat(500));
        }));
        assert!(draft.is_ok());
    }

    // UT-03
    #[test]
    fn requires_the_due_date_on_or_after_the_issue_date() {
        assert_eq!(
            rejection(input_with(|input| input.due_date = date(2026, 11, 30))),
            "The due date must be on or after the issue date"
        );
        assert!(validate_input(input_with(|input| input.due_date = input.issue_date)).is_ok());
    }

    // UT-04
    #[test]
    fn requires_a_payment_date_exactly_for_paid_invoices() {
        assert_eq!(
            rejection(input_with(|input| input.status = "paid".to_owned())),
            "A paid invoice needs a payment date"
        );
        assert_eq!(
            rejection(input_with(|input| {
                input.status = "paid".to_owned();
                input.paid_on = Some(date(2026, 11, 30));
            })),
            "The payment date must be on or after the issue date"
        );
        for status in ["open", "cancelled"] {
            assert_eq!(
                rejection(input_with(|input| {
                    input.status = status.to_owned();
                    input.paid_on = Some(date(2026, 12, 2));
                })),
                "Only a paid invoice can have a payment date"
            );
        }
    }

    #[test]
    fn maps_each_status_to_its_settlement() {
        let paid = validate_input(input_with(|input| {
            input.status = "paid".to_owned();
            input.paid_on = Some(input.issue_date);
        }))
        .unwrap();
        assert_eq!(
            paid.settlement,
            Settlement::Paid {
                on: date(2026, 12, 1)
            }
        );

        let cancelled =
            validate_input(input_with(|input| input.status = "cancelled".to_owned())).unwrap();
        assert_eq!(cancelled.settlement, Settlement::Cancelled);
    }

    // UT-05
    #[test]
    fn links_only_issued_invoices_to_incomes() {
        let income_id = Some(Uuid::new_v4());
        assert_eq!(
            rejection(input_with(|input| {
                input.direction = "received".to_owned();
                input.income_id = income_id;
            })),
            "Only an issued invoice can be linked to an income"
        );
        let draft = validate_input(input_with(|input| input.income_id = income_id)).unwrap();
        assert_eq!(draft.income_id, income_id);
    }

    // UT-08
    #[test]
    fn builds_a_list_query_with_defaults() {
        let query = validate_filters(InvoiceFilters::default()).unwrap();
        assert_eq!(
            query,
            ListQuery {
                page: 1,
                per_page: 10,
                search_pattern: None,
                direction: None,
                status: None,
                overdue_only: false,
                from: None,
                to: None,
                sort_column: "due_date",
                sort_order: "ASC",
            }
        );
        assert_eq!((query.limit(), query.offset()), (10, 0));
    }

    #[test]
    fn builds_a_list_query_from_every_filter() {
        let query = validate_filters(InvoiceFilters {
            page: 3,
            per_page: 100,
            q: Some("  acme ".to_owned()),
            direction: Some("issued".to_owned()),
            status: Some("open".to_owned()),
            overdue: true,
            from: Some(date(2026, 1, 1)),
            to: Some(date(2026, 1, 1)),
            sort_by: "amount_cents".to_owned(),
            sort_order: "desc".to_owned(),
        })
        .unwrap();

        assert_eq!(query.search_pattern.as_deref(), Some("%acme%"));
        assert_eq!(query.direction, Some(Direction::Issued));
        assert_eq!(query.status, Some(InvoiceStatus::Open));
        assert!(query.overdue_only);
        assert_eq!(
            (query.sort_column, query.sort_order),
            ("amount_cents", "DESC")
        );
        assert_eq!((query.limit(), query.offset()), (100, 200));
    }

    #[test]
    fn ignores_blank_select_filters() {
        let query = validate_filters(InvoiceFilters {
            q: Some("  ".to_owned()),
            direction: Some(String::new()),
            status: Some(" ".to_owned()),
            ..InvoiceFilters::default()
        })
        .unwrap();
        assert_eq!(
            (query.search_pattern, query.direction, query.status),
            (None, None, None)
        );
    }

    #[test]
    fn allowlists_every_sort_field() {
        for field in [
            "invoice_number",
            "partner_name",
            "amount_cents",
            "issue_date",
            "due_date",
            "status",
        ] {
            let filters = InvoiceFilters {
                sort_by: field.to_owned(),
                ..InvoiceFilters::default()
            };
            assert_eq!(validate_filters(filters).unwrap().sort_column, field);
        }
    }

    #[test]
    fn rejects_invalid_listing_filters() {
        let cases = [
            InvoiceFilters {
                page: 0,
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                per_page: 0,
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                per_page: 101,
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                q: Some("x".repeat(121)),
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                direction: Some("outgoing".to_owned()),
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                status: Some("late".to_owned()),
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                from: Some(date(2026, 2, 1)),
                to: Some(date(2026, 1, 1)),
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                sort_by: "id; DROP TABLE invoices".to_owned(),
                ..InvoiceFilters::default()
            },
            InvoiceFilters {
                sort_order: "sideways".to_owned(),
                ..InvoiceFilters::default()
            },
        ];
        for filters in cases {
            let description = format!("{filters:?}");
            let error = validate_filters(filters).expect_err(&description);
            assert_eq!(
                error.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{description}"
            );
        }
    }
}
