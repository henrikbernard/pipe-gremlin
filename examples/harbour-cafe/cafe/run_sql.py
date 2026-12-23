"""Runs SQL files, one after another: python -m cafe.run_sql sql/silver"""

import sys
from pathlib import Path

from cafe.db import connect


def main() -> None:
    place = Path(sys.argv[1])
    files = sorted(place.glob("*.sql")) if place.is_dir() else [place]
    with connect() as db:
        for file in files:
            print(file)
            db.execute(file.read_text())


if __name__ == "__main__":
    main()
