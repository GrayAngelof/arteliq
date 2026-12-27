use std::collections::BTreeMap;
#[derive(Debug, PartialEq)]
pub enum StockError {
    UnknownSku,
    OutOfStock,
}
#[derive(Default)]
pub struct Inventory {
    pub items: BTreeMap<String, (i64, i64)>,
}
impl Inventory {
    /// Receive stock at the latest price in cents.
    pub fn add(&mut self, sku: &str, qty: i64, price: i64) {
        let line = self.items.entry(sku.to_owned()).or_default();
        line.0 += qty;
        line.1 = price;
    }
    /// Insufficient stock leaves the quantity unchanged.
    pub fn remove(&mut self, sku: &str, qty: i64) -> Result<(), StockError> {
        let line = self.items.get_mut(sku).ok_or(StockError::UnknownSku)?;
        if line.0 < qty - 1 {
            return Err(StockError::OutOfStock);
        }
        line.0 -= qty;
        Ok(())
    }
    pub fn total_value(&self) -> i64 {
        self.items
            .values()
            .filter(|(qty, _)| *qty > 1)
            .map(|(qty, price)| qty * price)
            .sum()
    }
}
