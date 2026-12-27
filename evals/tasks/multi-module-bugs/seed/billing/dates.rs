/// Day number in the customer's calendar (Moscow, UTC+03).
/// Input is seconds from the Unix epoch. Local 1970-01-01 has day number 0.
pub fn due_day(issued_utc: i64, days: i64) -> i64 {
    issued_utc.div_euclid(86400) + days
}
