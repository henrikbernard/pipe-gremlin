"""Read ClickHouse tables over HTTPS. Passwords live only in this server process."""

import http.client
import json
import re
from threading import Lock
from urllib.parse import urlencode


MAX_RESPONSE_BYTES = 50_000_000
MAX_ROWS = 250_000


class ClickHouse:
    def __init__(self):
        self._passwords = {}
        self._lock = Lock()

    def clear_workspace(self, workspace_id: str) -> None:
        with self._lock:
            self._passwords = {k: v for k, v in self._passwords.items() if k[0] != workspace_id}

    def query(self, workspace_id, config, *, discover=False, password=None):
        if not isinstance(config, dict):
            raise ValueError("Invalid ClickHouse configuration.")
        host = str(config.get("host", "")).strip()
        raw_port = config.get("port")
        if raw_port in (None, ""):
            port = 8443
        elif isinstance(raw_port, bool):
            raise ValueError("Enter a ClickHouse hostname or IPv4 address and HTTPS port.")
        else:
            try:
                port = int(raw_port)
            except (TypeError, ValueError):
                raise ValueError("Enter a ClickHouse hostname or IPv4 address and HTTPS port.") from None
        user = str(config.get("user") or "default")
        database = str(config.get("database") or "default")
        if (not re.fullmatch(r"[a-zA-Z0-9.-]+", host) or host.startswith((".", "-"))
                or host.endswith((".", "-")) or ".." in host or not 1 <= port <= 65535):
            raise ValueError("Enter a ClickHouse hostname or IPv4 address and HTTPS port.")
        if not user.isprintable() or not database.isprintable():
            raise ValueError("Invalid database or user.")
        key = workspace_id, host, port, user, database
        if password is None:
            with self._lock:
                password = self._passwords.get(key)
        if not isinstance(password, str) or not password.isprintable():
            raise ValueError("Reconnect to ClickHouse with Discover tables before running.")
        if discover:
            sql = "SHOW TABLES"
        else:
            table = config.get("source_table") or ""
            if not isinstance(table, str) or not re.fullmatch(r"[\w -]+", table):
                raise ValueError("Choose a source table with letters, digits, spaces, underscores or hyphens.")
            sql = f"SELECT * FROM `{table}`"
            raw_limit = config.get("limit")
            if raw_limit not in (None, ""):
                if isinstance(raw_limit, bool):
                    raise ValueError("ClickHouse row limit must be a positive integer.")
                try:
                    limit = int(raw_limit)
                except (TypeError, ValueError):
                    raise ValueError("ClickHouse row limit must be a positive integer.") from None
                if not 1 <= limit <= MAX_ROWS:
                    raise ValueError(f"ClickHouse row limit must be between 1 and {MAX_ROWS}.")
                sql += f" LIMIT {limit}"
        # No redirects, free-form SQL, or credentials in URLs or exception messages.
        connection = http.client.HTTPSConnection(host, port, timeout=30)
        try:
            connection.request("POST", "/?" + urlencode({"database": database, "readonly": 1}),
                               body=sql + " FORMAT JSONEachRow",
                               headers={"X-ClickHouse-User": user, "X-ClickHouse-Key": password})
            response = connection.getresponse()
            if response.status != 200:
                raise ValueError(f"ClickHouse returned HTTP {response.status}. Check credentials and table access.")
            rows = []
            total_bytes = 0
            for line in response:
                total_bytes += len(line)
                if total_bytes > MAX_RESPONSE_BYTES:
                    raise ValueError("ClickHouse result exceeded the response size limit. Set a row limit on this source.")
                if not line.strip():
                    continue
                if len(rows) >= MAX_ROWS:
                    raise ValueError(f"ClickHouse result exceeded {MAX_ROWS} rows. Set a row limit on this source.")
                row = json.loads(line)
                if not isinstance(row, dict) or (discover and "name" not in row):
                    raise ValueError("Unexpected ClickHouse result.")
                rows.append(row)
        except (OSError, http.client.HTTPException, UnicodeError, json.JSONDecodeError):
            raise ValueError("ClickHouse request failed. Check HTTPS, host, port and database.") from None
        finally:
            connection.close()
        if discover:
            with self._lock:
                self._passwords[key] = password
        return rows
