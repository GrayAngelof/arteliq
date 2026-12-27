use super::{dates, money};
pub struct Line {
    pub qty: i64,
    pub price_kopecks: i64,
    pub vat: i64,
}
pub struct Invoice {
    pub issued_utc: i64,
    pub lines: Vec<Line>,
    pub pay_days: i64,
}
impl Invoice {
    pub fn subtotal(&self) -> i64 {
        self.lines.iter().map(|l| l.qty * l.price_kopecks).sum()
    }
    pub fn vat_total(&self) -> i64 {
        money::tax(self.subtotal(), self.lines.first().map_or(0, |l| l.vat))
    }
    pub fn total(&self) -> i64 {
        self.subtotal() + self.vat_total()
    }
    pub fn due(&self) -> i64 {
        dates::due_day(self.issued_utc, self.pay_days)
    }
}
