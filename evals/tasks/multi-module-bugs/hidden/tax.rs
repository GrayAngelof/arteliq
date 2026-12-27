#[path = "../billing/mod.rs"]
mod billing;
use billing::{Invoice, Line};
#[test]
fn mixed_rates() {
    let line = |qty, price_kopecks, vat| Line {
        qty,
        price_kopecks,
        vat,
    };
    let i = Invoice {
        issued_utc: 0,
        lines: vec![line(3, 1010, 20), line(1, 9999, 10), line(2, 500, 0)],
        pay_days: 10,
    };
    assert_eq!(i.subtotal(), 14029);
    assert_eq!(i.vat_total(), 1606);
    assert_eq!(i.total(), 15635);
    assert_eq!(billing::money::tax(-9999, 10), -1000);
}
