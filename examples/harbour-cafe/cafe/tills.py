"""Stands in for the SQL Server of the tills, so that you can try this without one.

With a real one, connect() would be something like pyodbc.connect(os.environ["TILLS_DB"]).
The data is made up, and it's the same every time.
"""

import random
import sqlite3
from datetime import datetime, timedelta

FIRST = "Ada Bo Cleo Dina Emil Fay Gus Hana Ivo Jo Kim Liv Milo Nora Otto Pia Quin Rosa Sem Tess Uma Vera Wim Yara Zeno".split()
LAST = "Berg Dahl Eng Falk Holm Lind Moe Nygaard Strand Vik".split()
PRODUCTS = [
    ("Filter coffee", "Coffee", 280), ("Espresso", "Coffee", 250), ("Flat white", "Coffee", 390), ("Iced latte", "coffee ", 430),
    ("Green tea", "Tea", 300), ("Mint tea", "Tea", 320), ("Chai", "tea", 410),
    ("Cinnamon bun", "Bakery", 350), ("Rye bread", "Bakery", 520), ("Almond cake", "Bakery", 460),
    ("Fish soup", "Lunch", 990), ("Shrimp sandwich", "Lunch", 1150), ("Lentil salad", "Lunch", 890),
]
START = datetime(2026, 3, 1, 7)
DAYS = 90


def connect() -> sqlite3.Connection:
    dice = random.Random(4747)
    db = sqlite3.connect(":memory:")
    db.executescript(
        """
        CREATE TABLE "dbo.Customers" (CustomerId INT, FullName TEXT, Email TEXT, JoinedAt TEXT);
        CREATE TABLE "dbo.Products" (ProductId INT, Title TEXT, Category TEXT, PriceCents INT);
        CREATE TABLE "dbo.Sales" (SaleId INT, ProductId INT, CustomerId INT, Quantity INT, SoldAt TEXT, Voided INT);
        """
    )
    customers = []
    for i in range(1, 301):
        first, last = dice.choice(FIRST), dice.choice(LAST)
        joined = START - timedelta(days=dice.randint(1, 700))
        customers.append((i, f"{first} {last}", f"{first}.{last}{i}@example.com".lower(), joined.isoformat(" ")))
    products = [(i, *product) for i, product in enumerate(PRODUCTS, 1)]
    sales = []
    for day in range(DAYS):
        weekend = (START + timedelta(days=day)).weekday() >= 5
        for _ in range(dice.randint(70, 110) if weekend else dice.randint(35, 65)):
            sold = START + timedelta(days=day, minutes=dice.randint(0, 11 * 60))
            # Most people pay without a card. Two cards belong to nobody any more.
            customer = dice.choice([None, None, dice.randint(1, 300), dice.randint(1, 302)])
            product = dice.randint(1, len(products))
            sales.append((len(sales) + 1, product, customer, dice.choice([1, 1, 1, 2, 3]), sold.isoformat(" "), int(dice.random() < 0.02)))
    db.executemany('INSERT INTO "dbo.Customers" VALUES (?, ?, ?, ?)', customers)
    db.executemany('INSERT INTO "dbo.Products" VALUES (?, ?, ?, ?)', products)
    db.executemany('INSERT INTO "dbo.Sales" VALUES (?, ?, ?, ?, ?, ?)', sales)
    return db
