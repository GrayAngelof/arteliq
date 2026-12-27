#[path = "../inventory.rs"]
mod inventory;
use inventory::*;
#[test]
fn rejected_removal_is_atomic() {
    let mut inv = Inventory::default();
    inv.add("a", 2, 1000);
    assert_eq!(inv.remove("a", 3), Err(StockError::OutOfStock));
    assert_eq!(inv.items["a"].0, 2);
    inv.remove("a", 2).unwrap();
    assert_eq!(inv.items["a"].0, 0);
    assert_eq!(inv.remove("a", 1), Err(StockError::OutOfStock));
    assert_eq!(inv.remove("z", 1), Err(StockError::UnknownSku));
}
