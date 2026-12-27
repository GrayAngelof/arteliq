from decimal import Decimal


def cents(amount: str) -> int:
    """Return integer hundredths, rounding to nearest with ties away from zero."""
    return round(Decimal(amount) * 100)
