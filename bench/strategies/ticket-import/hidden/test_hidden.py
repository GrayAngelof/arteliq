import json
import subprocess
import sys
import unittest

import tickets


def cli(*args, data=""):
    return subprocess.run([sys.executable, "cli.py", *args], input=data, capture_output=True,
                          encoding="utf-8", timeout=10)


class ImportTests(unittest.TestCase):
    def test_order_identity_and_duplicates(self):
        text = "\nid,title\r\n b , one \r\n\r\nB,two\nb,one\n007,three\n7,four\n"
        self.assertEqual(tickets.import_csv(text), [
            {"id": key, "title": title} for key, title in
            [("b", "one"), ("B", "two"), ("007", "three"), ("7", "four")]])

    def test_header_only(self):
        self.assertEqual(tickets.import_csv("id,title\n\n"), [])

    def test_bad_rows(self):
        for text in ["", "title,id\nA,B", "id,title\n1", "id,title\n1,foo,bar",
                     "id,title\n ,valid", "id,title\n1, ", "id,title\n1,x\n 1 ,y"]:
            with self.subTest(text=text), self.assertRaises(ValueError):
                tickets.import_csv(text)

    def test_multiline_cli(self):
        result = cli("import", data='id,title\n42,"Срочно, ""сеть""\nофис"\n')
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout), [{"id": "42", "title": 'Срочно, "сеть"\nофис'}])

    def test_atomic_failure(self):
        for row in ["1,other", "bad", "2, "]:
            result = cli("import", data=f"id,title\n1,first\n{row}\n")
            self.assertEqual(result.returncode, 2)
            self.assertEqual(result.stdout, "")
            self.assertTrue(result.stderr.strip())

    def test_legacy(self):
        expected = {"id": "3", "title": "  архив  "}
        self.assertEqual(tickets.create(3, expected["title"]), expected)
        result = cli("create", "3", expected["title"])
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout), expected)
