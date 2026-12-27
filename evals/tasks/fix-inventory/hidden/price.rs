#[path = "../inventory.rs"]
mod inventory;
use inventory::*;
#[test]
fn singleton_and_repricing() {
    let mut inv = Inventory::default();
    inv.add("b", 1, 500);
    inv.add("c", 3, 200);
    assert_eq!(inv.total_value(), 1100);
    inv.add("b", 1, 475);
    assert_eq!(inv.total_value(), 1550);
    inv.remove("c", 2).unwrap();
    assert_eq!(inv.total_value(), 1150);
}
