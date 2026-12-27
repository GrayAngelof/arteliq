import unittest

import tickets


class Tickets(unittest.TestCase):
    def test_create(self):
        self.assertEqual(tickets.create(7, " X "), {"id": "7", "title": " X "})

    def test_import(self):
        self.assertEqual(tickets.import_csv("id,title\n1,Example"), [tickets.create(1, "Example")])
