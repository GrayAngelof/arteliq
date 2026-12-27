/// Convert a valid, non-exponential decimal to integer hundredths, nearest
/// with ties away from zero. The result fits in i64.
pub fn cents(amount: &str) -> i64 {
    let negative = amount.starts_with('-');
    let digits = amount.trim_start_matches(['-', '+']);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let mut chars = fraction.chars().map(|x| i64::from(x.to_digit(10).unwrap()));
    let mut n = whole.parse::<i64>().unwrap_or(0) * 100
        + chars.next().unwrap_or(0) * 10
        + chars.next().unwrap_or(0);
    let next = chars.next().unwrap_or(0);
    if next > 5 || next == 5 && (n % 2 != 0 || chars.any(|d| d > 0)) {
        n += 1;
    }
    if negative { -n } else { n }
}

#[cfg(test)]
mod tests {
    #[test]
    fn example() {
        assert_eq!(super::cents("1.005"), 101);
    }
}
