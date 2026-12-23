"""Copies everything from the tills into the bronze tables, the way it is."""

from cafe import tills
from cafe.db import connect

TABLES = {
    "dbo.Customers": "bronze.customers",
    "dbo.Products": "bronze.products",
    "dbo.Sales": "bronze.sales",
}


def main() -> None:
    source = tills.connect()
    with connect() as db, db.cursor() as cursor:
        for theirs, ours in TABLES.items():
            rows = source.execute(f'SELECT * FROM "{theirs}"')
            names = ", ".join(column[0].lower() for column in rows.description)
            cursor.execute(f"TRUNCATE {ours}")
            count = 0
            with cursor.copy(f"COPY {ours} ({names}) FROM STDIN") as copy:
                for row in rows:
                    copy.write_row(row)
                    count += 1
            print(f"{ours}: {count} rows")


if __name__ == "__main__":
    main()
