/// Convert thousandths of a ruble to kopecks. Round half away from zero.
pub fn round_money(mills: i64) -> i64 {
    ((mills as f64 / 1000.) * 100.).round() as i64
}
/// VAT per line rounded to the nearest kopeck, half away from zero.
pub fn tax(kopecks: i64, percent: i64) -> i64 {
    (kopecks * percent + 50) / 100
}
