"""Unit tests for math_utils module."""

import pytest
from math_utils import add_numbers


class TestAddNumbers:
    """Test suite for the add_numbers function."""

    def test_add_integers(self):
        for a, b, expected in [
            (2, 3, 5),
            (-2, -3, -5),
            (-1, 1, 0),
            (5, -3, 2),
            (0, 5, 5),
            (5, 0, 5),
            (0, 0, 0),
            (10**18, 10**18, 2 * 10**18),
        ]:
            assert add_numbers(a, b) == expected, (a, b)

    def test_add_floats(self):
        """Adding floating-point numbers works correctly."""
        assert add_numbers(1.5, 2.5) == 4.0
        assert add_numbers(0.1, 0.2) == pytest.approx(0.3)

    def test_type_coercion(self):
        """Mixed int and float arguments work correctly."""
        result = add_numbers(1, 2.5)
        assert result == 3.5
        assert isinstance(result, float)
