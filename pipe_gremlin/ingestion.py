"""Data ingestion extractors: synthetic industrial streams, CSV/JSON, HTTP, Webhooks."""

from __future__ import annotations

import csv
import glob
import io
import json
import random
import sqlite3
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

from .clickhouse import ClickHouse
from .db import MetaStore
from .models import quote_ident

REGIONS = ["NA-EAST", "NA-WEST", "EU-CENTRAL", "APAC-SG", "LATAM-BR"]
TIERS = ["enterprise", "growth", "starter", "self_serve"]
DEVICES = ["desktop", "mobile", "tablet", "api_sdk"]
PAGES = ["/checkout", "/pricing", "/catalog", "/cart", "/account", "/docs", "/billing"]
STATUSES = ["completed", "completed", "completed", "completed", "shipped", "refunded", "cancelled"]
CHANNELS = ["organic", "paid_search", "partner", "direct", "referral"]
DOMAINS = ["acme.io", "globex.com", "initech.co", "stark.ai", "umbrella.net", "tempmail.xyz"]
FIRST_NAMES = [
    "Elena", "Marcus", "Sora", "Devon", "Priya", "Liam", "Nadia", "Kenji",
    "Camille", "Tariq", "Hannah", "Mateo", "Zoe", "Viktor", "Amara", "Noah",
]
LAST_NAMES = [
    "Vance", "Chen", "Patel", "Okafor", "Lindqvist", "Kowalski", "Moreau", "Sato",
    "Alvarez", "Mercer", "Haddad", "Novak", "Kim", "Silva", "Bauer", "Singh",
]


def _coerce_scalar(val: str) -> Any:
    s = val.strip()
    if s == "" or s.lower() in ("null", "none", "nan"):
        return None
    if s.lower() == "true":
        return True
    if s.lower() == "false":
        return False
    try:
        if "." not in s and "e" not in s.lower():
            return int(s)
        return float(s)
    except ValueError:
        return val


def generate_synthetic(dataset: str, config: dict[str, Any]) -> list[dict[str, Any]]:
    """Generate realistic analytical records with optional chaos/anomaly toggles."""
    batch_size = max(1, min(int(config.get("batch_size", 120)), 5000))
    seed = config.get("seed")
    rng = random.Random(seed) if seed not in (None, "") else random.Random()
    null_rate = float(config.get("null_rate", 0.02))
    dup_rate = float(config.get("duplicate_rate", 0.03))
    outlier_rate = float(config.get("outlier_rate", 0.02))
    schema_drift = bool(config.get("schema_drift", False))
    partition_date = config.get("partition_date")
    if partition_date:
        try:
            base_dt = datetime.fromisoformat(str(partition_date)).replace(tzinfo=timezone.utc)
        except ValueError:
            base_dt = datetime.now(timezone.utc)
    else:
        base_dt = datetime.now(timezone.utc)

    rows: list[dict[str, Any]] = []

    if dataset == "ecommerce_orders":
        for i in range(1, batch_size + 1):
            cust_id = f"CUST-{rng.randint(1001, 1080)}"
            amount = round(rng.lognormvariate(4.7, 0.85), 2)
            if rng.random() < outlier_rate:
                amount = round(rng.uniform(4500.0, 14500.0), 2)
            status = rng.choice(STATUSES)
            domain = rng.choice(DOMAINS)
            email = f"buyer{rng.randint(10, 999)}@{domain}"
            ts = base_dt - timedelta(minutes=rng.randint(0, 1440))
            rec: dict[str, Any] = {
                "order_id": f"ORD-{int(base_dt.timestamp()) % 100000}-{i:04d}",
                "customer_id": cust_id,
                "customer_email": None if rng.random() < null_rate else email,
                "region": rng.choice(REGIONS),
                "channel": rng.choice(CHANNELS),
                "items_count": rng.randint(1, 9),
                "amount_usd": None if rng.random() < (null_rate / 2) else amount,
                "discount_usd": round(amount * rng.choice([0.0, 0.0, 0.05, 0.1, 0.15]), 2),
                "status": status,
                "payment_method": rng.choice(["card", "card", "wire", "ach", "wallet"]),
                "ip_address": f"10.{rng.randint(1,254)}.{rng.randint(1,254)}.{rng.randint(1,254)}",
                "created_at": ts.isoformat(timespec="seconds").replace("+00:00", "Z"),
            }
            if schema_drift:
                # Rename amount_usd -> gross_amount_cents to simulate upstream breaking schema drift
                rec["gross_amount_cents"] = int((rec.pop("amount_usd") or 0) * 100)
                rec["fx_rate"] = round(rng.uniform(0.88, 1.15), 4)
            rows.append(rec)
            if rng.random() < dup_rate:
                rows.append(dict(rec))

    elif dataset == "crm_customers":
        count = max(80, min(batch_size, 500))
        for cid in range(1001, 1001 + count):
            fn = rng.choice(FIRST_NAMES)
            ln = rng.choice(LAST_NAMES)
            dom = rng.choice(DOMAINS[:5])
            signup = base_dt - timedelta(days=rng.randint(5, 900))
            rec = {
                "customer_id": f"CUST-{cid}",
                "full_name": f"{fn} {ln}",
                "email": f"{fn.lower()}.{ln.lower()}{cid % 100}@{dom}",
                "phone": f"+1-555-{rng.randint(100,999)}-{rng.randint(1000,9999)}",
                "ssn_last4": f"***-**-{rng.randint(1000,9999)}",
                "tier": rng.choice(TIERS),
                "region": rng.choice(REGIONS),
                "account_manager": rng.choice(["A. Rivera", "M. Sato", "K. Patel", "J. Vance"]),
                "signup_date": signup.date().isoformat(),
                "is_active": 1 if rng.random() > 0.08 else 0,
            }
            rows.append(rec)

    elif dataset == "web_clickstream":
        for i in range(1, batch_size + 1):
            sess = f"SES-{rng.randint(10000, 10000 + max(25, batch_size // 3))}"
            page = rng.choice(PAGES)
            ts = base_dt - timedelta(seconds=rng.randint(0, 7200))
            rows.append(
                {
                    "event_id": f"EVT-{i:06d}",
                    "session_id": sess,
                    "customer_id": f"CUST-{rng.randint(1001, 1080)}" if rng.random() > 0.25 else None,
                    "page_path": page,
                    "device": rng.choice(DEVICES),
                    "region": rng.choice(REGIONS),
                    "latency_ms": round(rng.lognormvariate(4.4, 0.65), 1),
                    "converted": 1 if (page == "/checkout" and rng.random() < 0.42) else 0,
                    "event_ts": ts.isoformat(timespec="seconds").replace("+00:00", "Z"),
                }
            )

    elif dataset == "iot_sensors":
        turbines = [f"TURB-{n:03d}" for n in range(1, 25)]
        for i in range(1, batch_size + 1):
            temp = round(rng.gauss(74.0, 7.5), 2)
            vib = round(abs(rng.gauss(2.1, 0.8)), 3)
            if rng.random() < outlier_rate:
                temp = round(rng.uniform(108.0, 132.0), 2)
                vib = round(rng.uniform(7.5, 12.0), 3)
            ts = base_dt - timedelta(seconds=rng.randint(0, 3600))
            rows.append(
                {
                    "reading_id": f"RD-{i:06d}",
                    "machine_id": rng.choice(turbines),
                    "plant_zone": rng.choice(["SECTOR-A", "SECTOR-B", "SECTOR-C", "FOUNDRY-CORE"]),
                    "temperature_c": None if rng.random() < null_rate else temp,
                    "vibration_mm_s": vib,
                    "power_kw": round(rng.uniform(180.0, 520.0), 1),
                    "rpm": rng.randint(1150, 1850),
                    "recorded_at": ts.isoformat(timespec="seconds").replace("+00:00", "Z"),
                }
            )

    elif dataset == "fintech_ledger":
        for i in range(1, batch_size + 1):
            amt = round(rng.lognormvariate(5.2, 1.1), 2)
            if rng.random() < outlier_rate:
                amt = round(rng.uniform(25000.0, 95000.0), 2)
            ts = base_dt - timedelta(minutes=rng.randint(0, 720))
            rows.append(
                {
                    "tx_id": f"TX-{int(base_dt.timestamp()) % 100000}-{i:05d}",
                    "account_id": f"ACCT-{rng.randint(2001, 2090)}",
                    "counterparty": rng.choice(["STRIPE", "MERCURY", "WIRE-INTL", "ACH-PAYROLL", "CRYPTO-RAMP", "AWS-CLOUD"]),
                    "direction": rng.choice(["debit", "credit"]),
                    "amount_usd": amt,
                    "currency": rng.choice(["USD", "USD", "USD", "EUR", "GBP"]),
                    "country_code": rng.choice(["US", "US", "DE", "GB", "SG", "KY", "BR"]),
                    "card_pan_masked": f"4111-****-****-{rng.randint(1000,9999)}",
                    "tx_ts": ts.isoformat(timespec="seconds").replace("+00:00", "Z"),
                }
            )
    else:
        for i in range(1, batch_size + 1):
            rows.append(
                {
                    "id": i,
                    "key": f"item_{i}",
                    "value": round(rng.uniform(10.0, 500.0), 2),
                    "created_at": base_dt.isoformat(timespec="seconds").replace("+00:00", "Z"),
                }
            )

    return rows


def parse_csv_payload(text: str) -> list[dict[str, Any]]:
    reader = csv.DictReader(io.StringIO(text.strip()))
    rows: list[dict[str, Any]] = []
    for raw in reader:
        rows.append({k.strip(): _coerce_scalar(v or "") for k, v in raw.items() if k is not None})
    return rows


def parse_json_payload(text: str) -> list[dict[str, Any]]:
    stripped = text.strip()
    if not stripped:
        return []
    try:
        data = json.loads(stripped)
        if isinstance(data, list):
            return [r if isinstance(r, dict) else {"value": r} for r in data]
        if isinstance(data, dict):
            # Look for common array wrappers
            for k in ("rows", "data", "items", "records", "results"):
                if isinstance(data.get(k), list):
                    return [r if isinstance(r, dict) else {"value": r} for r in data[k]]
            return [data]
    except json.JSONDecodeError:
        # Try NDJSON
        rows = []
        for line in stripped.splitlines():
            line = line.strip()
            if not line:
                continue
            obj = json.loads(line)
            rows.append(obj if isinstance(obj, dict) else {"value": obj})
        return rows
    return []


def _extract_json_path(data: Any, path_expr: str) -> Any:
    if not path_expr:
        return data
    cur = data
    for seg in path_expr.split("."):
        seg = seg.strip()
        if not seg:
            continue
        if isinstance(cur, dict):
            cur = cur.get(seg)
        elif isinstance(cur, list) and seg.isdigit():
            idx = int(seg)
            cur = cur[idx] if 0 <= idx < len(cur) else None
        else:
            return None
    return cur


def _load_file_rows(path: Path, delimiter: str = "") -> list[dict[str, Any]]:
    ext = path.suffix.lower()
    text = path.read_text(encoding="utf-8-sig", errors="replace")
    if ext in (".json", ".ndjson", ".jsonl"):
        return parse_json_payload(text)
    if ext == ".tsv" or delimiter == "\t":
        reader = csv.DictReader(io.StringIO(text.strip()), delimiter="\t")
        return [{k.strip(): _coerce_scalar(v or "") for k, v in raw.items() if k is not None} for raw in reader]
    if delimiter:
        reader = csv.DictReader(io.StringIO(text.strip()), delimiter=delimiter)
        return [{k.strip(): _coerce_scalar(v or "") for k, v in raw.items() if k is not None} for raw in reader]
    return parse_csv_payload(text)


def run_ingestion_node(
    node: dict[str, Any],
    store: MetaStore,
    params: dict[str, Any] | None = None,
    clickhouse: ClickHouse | None = None,
) -> tuple[list[dict[str, Any]], list[str]]:
    """Execute an ingestion node and return (rows, log_lines)."""
    cfg = {**node.get("config", {}), **(params or {})}
    subtype = node.get("subtype") or cfg.get("source_type") or "file"
    logs: list[str] = []

    if subtype == "file":
        file_path = (cfg.get("file_path") or "").strip()
        if not file_path:
            raise ValueError("File extractor requires config.file_path (upload a file or specify a local path/glob).")
        delimiter = cfg.get("delimiter", "")
        matched = (
            sorted(mp for mp in glob.glob(file_path) if Path(mp).is_file())
            if any(ch in file_path for ch in "*?[]")
            else [file_path]
        )
        if not matched:
            raise FileNotFoundError(f"No files matched path/glob: {file_path}")
        rows: list[dict[str, Any]] = []
        for mp in matched:
            p = Path(mp)
            if not p.exists() or not p.is_file():
                raise FileNotFoundError(f"Source file not found: {p}")
            file_rows = _load_file_rows(p, delimiter=delimiter)
            if len(matched) > 1:
                for r in file_rows:
                    r["_source_file"] = p.name
            rows.extend(file_rows)
            logs.append(f"[INGEST:file] Loaded {len(file_rows)} rows from '{p.name}'.")
        return rows, logs

    if subtype == "clickhouse":
        if clickhouse is None:
            raise ValueError("ClickHouse connector unavailable.")
        # Run parameters must never redirect an authenticated connection.
        rows = clickhouse.query(node["workspace_id"], node["config"])
        return rows, [f"[INGEST:clickhouse] Extracted {len(rows)} rows."]

    if subtype == "sqlite":
        db_path = (cfg.get("db_path") or cfg.get("file_path") or "").strip()
        if not db_path:
            raise ValueError("SQLite connector requires config.db_path.")
        p = Path(db_path)
        if not p.exists():
            raise FileNotFoundError(f"External SQLite database not found: {p}")
        query = (node.get("code") or cfg.get("query") or "").strip()
        source_table = (cfg.get("source_table") or "").strip()
        if not query:
            if not source_table:
                raise ValueError("SQLite connector requires either a SQL query or config.source_table.")
            query = f"SELECT * FROM {quote_ident(source_table)}"
        conn = sqlite3.connect(f"{p.resolve().as_uri()}?mode=ro", uri=True, timeout=15.0)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA query_only = ON")
        try:
            fetched = conn.execute(query).fetchall()
            rows = [dict(r) for r in fetched]
        finally:
            conn.close()
        logs.append(f"[INGEST:sqlite] Queried '{p.name}' -> extracted {len(rows)} rows.")
        return rows, logs

    if subtype == "synthetic":
        dataset = cfg.get("dataset", "ecommerce_orders")
        rows = generate_synthetic(dataset, cfg)
        logs.append(f"[INGEST:synthetic] Generated {len(rows)} rows from stream '{dataset}'.")
        if cfg.get("schema_drift"):
            logs.append("[INGEST:warning] Schema drift injection ACTIVE (amount_usd -> gross_amount_cents).")
        # Also append any webhook payloads queued for this node!
        wh_rows = store.drain_webhooks(node["workspace_id"], node["env"], node["id"])
        if wh_rows:
            rows.extend(wh_rows)
            logs.append(f"[INGEST:webhook] Merged {len(wh_rows)} live webhook events.")
        return rows, logs

    if subtype == "csv":
        raw_text = node.get("code") or cfg.get("inline_data") or ""
        file_path = cfg.get("file_path")
        if file_path and not raw_text:
            raw_text = Path(file_path).read_text(encoding="utf-8")
        rows = parse_csv_payload(raw_text)
        logs.append(f"[INGEST:csv] Parsed {len(rows)} rows from CSV source.")
        return rows, logs

    if subtype == "json":
        raw_text = node.get("code") or cfg.get("inline_data") or ""
        file_path = cfg.get("file_path")
        if file_path and not raw_text:
            raw_text = Path(file_path).read_text(encoding="utf-8")
        rows = parse_json_payload(raw_text)
        logs.append(f"[INGEST:json] Parsed {len(rows)} rows from JSON/NDJSON source.")
        return rows, logs

    if subtype == "webhook":
        wh_rows = store.drain_webhooks(node["workspace_id"], node["env"], node["id"])
        logs.append(f"[INGEST:webhook] Drained {len(wh_rows)} buffered webhook events.")
        if not wh_rows and cfg.get("fallback_sample"):
            wh_rows = parse_json_payload(json.dumps(cfg["fallback_sample"]))
            logs.append(f"[INGEST:webhook] Loaded {len(wh_rows)} fallback sample events.")
        return wh_rows, logs

    if subtype == "http":
        url = cfg.get("url", "").strip()
        if not url:
            raise ValueError("HTTP ingestion node requires config.url")
        scheme = urlparse(url).scheme.lower()
        if scheme not in ("http", "https"):
            raise ValueError(f"HTTP ingestion node only supports http:// and https:// URLs (got '{scheme}').")
        method = (cfg.get("method") or "GET").upper()
        headers = {"User-Agent": "PipeGremlin/1.0", **(cfg.get("headers") or {})}
        payload_bytes = None
        if method in ("POST", "PUT") and cfg.get("request_body"):
            payload_bytes = json.dumps(cfg["request_body"]).encode("utf-8")
            headers.setdefault("Content-Type", "application/json")
        req = urllib.request.Request(url, data=payload_bytes, headers=headers, method=method)
        with urllib.request.urlopen(req, timeout=int(cfg.get("timeout", 12))) as resp:
            body = resp.read().decode("utf-8", errors="replace")
        json_root = (cfg.get("json_path") or "").strip()
        if body.lstrip().startswith(("{", "[")):
            if json_root:
                parsed = _extract_json_path(json.loads(body), json_root)
                rows = parse_json_payload(json.dumps(parsed))
            else:
                rows = parse_json_payload(body)
        else:
            rows = parse_csv_payload(body)
        logs.append(f"[INGEST:http] {method} {url} -> fetched {len(rows)} rows.")
        return rows, logs

    # Fallback: synthetic
    rows = generate_synthetic("ecommerce_orders", cfg)
    logs.append(f"[INGEST:{subtype}] Extracted {len(rows)} rows.")
    return rows, logs
