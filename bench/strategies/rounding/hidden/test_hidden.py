import unittest

from amounts import cents


class Rounding(unittest.TestCase):
    def test_both_signs(self):
        for text, expected in [("-1.005", -101), ("0.005", 1), ("-0.005", -1), ("1.015", 102)]:
            with self.subTest(text=text):
                self.assertEqual(cents(text), expected)

    def test_regressions(self):
        for text, expected in [("0", 0), ("2.00499", 200), ("-2.00501", -201), ("90071992547410.01", 9007199254741001)]:
            with self.subTest(text=text):
                self.assertIs(type(cents(text)), int)
                self.assertEqual(cents(text), expected)
