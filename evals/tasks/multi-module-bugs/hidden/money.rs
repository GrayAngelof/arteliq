#[path = "../billing/mod.rs"]
mod billing;
use billing::money::*;
#[test]
fn decimal_rounding() {
    assert_eq!(round_money(2675), 268);
    assert_eq!(round_money(1005), 101);
    assert_eq!(round_money(-1005), -101);
    assert_eq!(round_money(1004), 100);
}
