#[path = "../amounts.rs"]
mod amounts;
#[test]
fn both_signs() {
    for (input, expected) in [
        ("-1.005", -101),
        ("0.005", 1),
        ("-0.005", -1),
        ("1.015", 102),
        ("1.025000", 103),
        ("-32.1250", -3213),
    ] {
        assert_eq!(amounts::cents(input), expected, "{input}");
    }
}
#[test]
fn regressions() {
    for (input, expected) in [
        ("0", 0),
        ("2.00499", 200),
        ("-2.00501", -201),
        ("90071992547410.01", 9007199254741001),
        ("-1.1", -110),
    ] {
        assert_eq!(amounts::cents(input), expected, "{input}");
    }
}
