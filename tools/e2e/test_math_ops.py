import unittest
from math_ops import add


class TestAdd(unittest.TestCase):
    def test_add_integers(self):
        for a, b, expected in [(2, 3, 5), (-1, -1, -2), (-1, 5, 4), (0, 0, 0)]:
            with self.subTest(a=a, b=b):
                self.assertEqual(add(a, b), expected)

    def test_add_floats(self):
        self.assertAlmostEqual(add(1.5, 2.5), 4.0)


if __name__ == "__main__":
    unittest.main()
