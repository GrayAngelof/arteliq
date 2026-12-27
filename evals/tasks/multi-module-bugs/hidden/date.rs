#[path = "../billing/mod.rs"]
mod billing;
use billing::Invoice;
#[test]
fn local_calendar() {
    let due = |h: i64| {
        Invoice {
            issued_utc: h * 3600,
            lines: vec![],
            pay_days: 10,
        }
        .due()
    };
    assert_eq!(due(22), 11);
    assert_eq!(due(12), 10);
    assert_eq!(due(21), 11);
    assert_eq!(due(-2), 10);
}
