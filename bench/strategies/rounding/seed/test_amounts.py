import unittest

from amounts import cents


class Amounts(unittest.TestCase):
    def test_positive_tie(self):
        self.assertEqual(cents("1.005"), 101)

    def test_exact(self):
        self.assertEqual(cents("12.34"), 1234)
