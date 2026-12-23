"""How every step gets into Postgres."""

import os

import psycopg


def connect() -> psycopg.Connection:
    return psycopg.connect(os.environ["TARGET_DB"])
