"""Production-grade starter blueprints (industrial data factory topologies)."""

from __future__ import annotations

from typing import Any

from .db import MetaStore
from .models import new_id

BLUEPRINTS: dict[str, dict[str, Any]] = {
    "aether_commerce": {
        "id": "aether_commerce",
        "name": "AetherCommerce Revenue & Fraud Foundry",
        "description": "End-to-end multi-stream e-commerce, CRM & clickstream foundry with SQL smelters, Python fraud scoring, Quality Gates, Gold marts, PII governance, and BI export sinks.",
        "nodes": [
            {
                "key": "raw_orders",
                "name": "raw_orders",
                "node_type": "ingestion",
                "subtype": "synthetic",
                "layer": "bronze",
                "owner": "ingestion-team",
                "description": "Live global order stream (orders, amounts, channels, payment methods, buyer emails).",
                "tags": ["stream", "orders", "bronze"],
                "config": {
                    "dataset": "ecommerce_orders",
                    "batch_size": 160,
                    "seed": 42,
                    "null_rate": 0.02,
                    "duplicate_rate": 0.04,
                    "outlier_rate": 0.03,
                    "load_mode": "replace",
                },
                "x": 90,
                "y": 140,
            },
            {
                "key": "raw_customers",
                "name": "raw_customers",
                "node_type": "ingestion",
                "subtype": "synthetic",
                "layer": "bronze",
                "owner": "crm-team",
                "description": "CRM customer master table containing PII fields (email, phone, SSN last4) & account tiers.",
                "tags": ["crm", "pii", "bronze"],
                "config": {
                    "dataset": "crm_customers",
                    "batch_size": 90,
                    "seed": 108,
                    "load_mode": "replace",
                },
                "x": 90,
                "y": 320,
            },
            {
                "key": "raw_clickstream",
                "name": "raw_clickstream",
                "node_type": "ingestion",
                "subtype": "synthetic",
                "layer": "bronze",
                "owner": "telemetry-team",
                "description": "Web & SDK clickstream events with page latency, device telemetry, and checkout conversions.",
                "tags": ["telemetry", "clickstream", "bronze"],
                "config": {
                    "dataset": "web_clickstream",
                    "batch_size": 240,
                    "seed": 77,
                    "load_mode": "replace",
                },
                "x": 90,
                "y": 500,
            },
            {
                "key": "stg_orders_clean",
                "name": "stg_orders_clean",
                "node_type": "sql",
                "subtype": "smelter",
                "layer": "silver",
                "owner": "analytics-eng",
                "description": "Deduplicates orders by order_id, computes net revenue, and filters invalid/cancelled rows.",
                "tags": ["silver", "dedup", "orders"],
                "config": {"materialization": "table"},
                "code": """WITH ranked AS (
  SELECT
    order_id,
    customer_id,
    COALESCE(customer_email, 'unknown@missing.local') AS customer_email,
    region,
    channel,
    items_count,
    ROUND(COALESCE(amount_usd, 0), 2) AS amount_usd,
    ROUND(COALESCE(discount_usd, 0), 2) AS discount_usd,
    ROUND(COALESCE(amount_usd, 0) - COALESCE(discount_usd, 0), 2) AS net_amount_usd,
    status,
    payment_method,
    ip_address,
    created_at,
    ROW_NUMBER() OVER (PARTITION BY order_id ORDER BY created_at DESC) AS rn
  FROM {{ ref('raw_orders') }}
)
SELECT
  order_id,
  customer_id,
  customer_email,
  region,
  channel,
  items_count,
  amount_usd,
  discount_usd,
  net_amount_usd,
  status,
  payment_method,
  ip_address,
  created_at
FROM ranked
WHERE rn = 1
  AND amount_usd > 0
  AND status != 'cancelled'""",
                "x": 370,
                "y": 140,
            },
            {
                "key": "stg_customers_enriched",
                "name": "stg_customers_enriched",
                "node_type": "sql",
                "subtype": "smelter",
                "layer": "silver",
                "owner": "analytics-eng",
                "description": "Standardizes active CRM customer segments and calculates cohort tenure days.",
                "tags": ["silver", "crm", "pii"],
                "config": {"materialization": "table"},
                "code": """SELECT
  customer_id,
  full_name,
  email,
  phone,
  ssn_last4,
  UPPER(tier) AS customer_tier,
  region,
  account_manager,
  signup_date,
  CAST(julianday('now') - julianday(signup_date) AS INTEGER) AS tenure_days,
  is_active
FROM {{ ref('raw_customers') }}
WHERE is_active = 1""",
                "x": 370,
                "y": 320,
            },
            {
                "key": "qg_orders_contract",
                "name": "qg_orders_contract",
                "node_type": "quality",
                "subtype": "contract",
                "layer": "ops",
                "owner": "data-reliability",
                "description": "Blocking contract verifying uniqueness, non-null IDs, valid revenue bounds, and minimum batch volume.",
                "tags": ["sla", "contract", "gate"],
                "config": {
                    "checks": [
                        {"name": "order_id_not_null", "type": "not_null", "column": "order_id", "severity": "block"},
                        {"name": "order_id_unique", "type": "unique", "column": "order_id", "severity": "block"},
                        {"name": "positive_net_amount", "type": "range", "column": "net_amount_usd", "min": 0, "max": 50000, "severity": "block"},
                        {"name": "min_batch_volume", "type": "row_count", "min": 20, "severity": "block"},
                    ]
                },
                "x": 650,
                "y": 140,
            },
            {
                "key": "py_fraud_scorer",
                "name": "py_fraud_scorer",
                "node_type": "python",
                "subtype": "refinery",
                "layer": "silver",
                "owner": "risk-ml",
                "description": "Python ML heuristic refinery scoring every order (0-100 risk) via amount z-score, disposable domains, and payment signals.",
                "tags": ["python", "ml", "fraud"],
                "config": {"load_mode": "replace"},
                "code": """def transform(ctx):
    orders = ctx.input("qg_orders_contract")
    amounts = [float(r["net_amount_usd"] or 0) for r in orders]
    mean_amt = statistics.mean(amounts) if amounts else 0.0
    std_amt = statistics.pstdev(amounts) if len(amounts) > 1 else 1.0
    std_amt = std_amt if std_amt > 0 else 1.0

    scored = []
    high_risk = 0
    for r in orders:
        amt = float(r["net_amount_usd"] or 0)
        z = (amt - mean_amt) / std_amt
        score = 12.0
        if z > 1.8:
            score += min(45.0, z * 16.0)
        if "tempmail" in str(r.get("customer_email") or ""):
            score += 28.0
        if r.get("payment_method") == "wire" and amt > 1000:
            score += 18.0
        if int(r.get("items_count") or 1) >= 8:
            score += 9.0
        score = round(min(100.0, max(0.0, score)), 1)
        tier = "HIGH" if score >= 65 else ("MEDIUM" if score >= 35 else "LOW")
        if tier == "HIGH":
            high_risk += 1
        scored.append({
            "order_id": r["order_id"],
            "customer_id": r["customer_id"],
            "region": r["region"],
            "channel": r["channel"],
            "net_amount_usd": amt,
            "amount_zscore": round(z, 2),
            "risk_score": score,
            "risk_tier": tier,
            "created_at": r["created_at"],
        })

    ctx.log(f"Scored {len(scored)} orders: {high_risk} HIGH-risk flagged (mean=${mean_amt:.2f}).")
    ctx.metric("high_risk_orders", high_risk)
    ctx.metric("avg_risk_score", round(statistics.mean([x["risk_score"] for x in scored]), 2) if scored else 0.0)
    return scored
""",
                "x": 930,
                "y": 140,
            },
            {
                "key": "py_session_attribution",
                "name": "py_session_attribution",
                "node_type": "python",
                "subtype": "refinery",
                "layer": "silver",
                "owner": "growth-eng",
                "description": "Aggregates raw clickstream events into per-region, per-device funnel conversion & p95 latency metrics.",
                "tags": ["python", "attribution", "funnel"],
                "config": {"load_mode": "replace"},
                "code": """def transform(ctx):
    events = ctx.input("raw_clickstream")
    grouped = events.group_by(lambda r: (r["region"], r["device"]))
    out = []
    for (region, device), tbl in sorted(grouped.items()):
        sessions = len({r["session_id"] for r in tbl})
        conversions = sum(int(r.get("converted") or 0) for r in tbl)
        latencies = sorted(float(r.get("latency_ms") or 0) for r in tbl)
        p95 = latencies[int(0.95 * (len(latencies) - 1))] if latencies else 0.0
        out.append({
            "region": region,
            "device": device,
            "events_count": len(tbl),
            "unique_sessions": sessions,
            "conversions": conversions,
            "conversion_rate_pct": round((conversions / max(sessions, 1)) * 100.0, 2),
            "p95_latency_ms": round(p95, 1),
        })
    ctx.log(f"Computed attribution across {len(out)} region/device cohorts.")
    ctx.metric("cohorts_computed", len(out))
    return out
""",
                "x": 650,
                "y": 500,
            },
            {
                "key": "qg_fraud_sla",
                "name": "qg_fraud_sla",
                "node_type": "quality",
                "subtype": "contract",
                "layer": "ops",
                "owner": "risk-ml",
                "description": "Validates ML fraud score bounds [0, 100] and accepted risk tier enumeration.",
                "tags": ["ml-ops", "contract"],
                "config": {
                    "checks": [
                        {"name": "risk_score_bounds", "type": "range", "column": "risk_score", "min": 0, "max": 100, "severity": "block"},
                        {"name": "valid_risk_tiers", "type": "accepted_values", "column": "risk_tier", "values": ["LOW", "MEDIUM", "HIGH"], "severity": "block"},
                    ]
                },
                "x": 1200,
                "y": 140,
            },
            {
                "key": "mart_revenue_by_region",
                "name": "mart_revenue_by_region",
                "node_type": "sql",
                "subtype": "mart",
                "layer": "gold",
                "owner": "finance-bi",
                "description": "Gold analytical mart joining fraud-scored orders with enriched CRM tiers for regional revenue & risk KPIs.",
                "tags": ["gold", "revenue", "certified"],
                "config": {"materialization": "table"},
                "code": """SELECT
  f.region,
  COALESCE(c.customer_tier, 'UNCLASSIFIED') AS customer_tier,
  COUNT(*) AS order_count,
  ROUND(SUM(f.net_amount_usd), 2) AS net_revenue_usd,
  ROUND(AVG(f.net_amount_usd), 2) AS avg_order_value_usd,
  ROUND(AVG(f.risk_score), 1) AS avg_risk_score,
  SUM(CASE WHEN f.risk_tier = 'HIGH' THEN 1 ELSE 0 END) AS high_risk_orders
FROM {{ ref('qg_fraud_sla') }} f
LEFT JOIN {{ ref('stg_customers_enriched') }} c
  ON f.customer_id = c.customer_id
GROUP BY f.region, COALESCE(c.customer_tier, 'UNCLASSIFIED')
ORDER BY net_revenue_usd DESC""",
                "x": 1200,
                "y": 320,
            },
            {
                "key": "mart_executive_kpis",
                "name": "mart_executive_kpis",
                "node_type": "sql",
                "subtype": "mart",
                "layer": "gold",
                "owner": "exec-analytics",
                "description": "Executive Gold rollup combining regional revenue, fraud exposure, and web funnel conversion efficiency.",
                "tags": ["gold", "executive", "certified"],
                "config": {"materialization": "table"},
                "code": """WITH rev AS (
  SELECT
    region,
    SUM(order_count) AS total_orders,
    ROUND(SUM(net_revenue_usd), 2) AS total_revenue_usd,
    SUM(high_risk_orders) AS high_risk_orders
  FROM {{ ref('mart_revenue_by_region') }}
  GROUP BY region
),
web AS (
  SELECT
    region,
    SUM(unique_sessions) AS total_sessions,
    SUM(conversions) AS total_conversions,
    ROUND(AVG(p95_latency_ms), 1) AS avg_p95_latency_ms
  FROM {{ ref('py_session_attribution') }}
  GROUP BY region
)
SELECT
  r.region,
  r.total_orders,
  r.total_revenue_usd,
  r.high_risk_orders,
  ROUND(100.0 * r.high_risk_orders / MAX(r.total_orders, 1), 2) AS high_risk_rate_pct,
  COALESCE(w.total_sessions, 0) AS web_sessions,
  COALESCE(w.total_conversions, 0) AS web_conversions,
  COALESCE(w.avg_p95_latency_ms, 0) AS avg_p95_latency_ms
FROM rev r
LEFT JOIN web w ON r.region = w.region
ORDER BY r.total_revenue_usd DESC""",
                "x": 1470,
                "y": 390,
            },
            {
                "key": "sink_warehouse_export",
                "name": "sink_warehouse_export",
                "node_type": "sink",
                "subtype": "json",
                "layer": "gold",
                "owner": "bi-delivery",
                "description": "Publishes executive KPI mart to versioned JSON artifact ready for BI & external activation.",
                "tags": ["export", "bi", "sink"],
                "config": {"format": "json"},
                "x": 1730,
                "y": 390,
            },
        ],
        "edges": [
            ("raw_orders", "stg_orders_clean", "orders"),
            ("raw_customers", "stg_customers_enriched", "crm"),
            ("raw_clickstream", "py_session_attribution", "events"),
            ("stg_orders_clean", "qg_orders_contract", "validate"),
            ("qg_orders_contract", "py_fraud_scorer", "verified"),
            ("py_fraud_scorer", "qg_fraud_sla", "scores"),
            ("qg_fraud_sla", "mart_revenue_by_region", "scored_orders"),
            ("stg_customers_enriched", "mart_revenue_by_region", "customers"),
            ("mart_revenue_by_region", "mart_executive_kpis", "revenue"),
            ("py_session_attribution", "mart_executive_kpis", "funnel"),
            ("mart_executive_kpis", "sink_warehouse_export", "publish"),
        ],
    },
    "iot_foundry": {
        "id": "iot_foundry",
        "name": "Helios Industrial Turbine Telemetry Fleet",
        "description": "Real-time IoT turbine sensor ingestion, thermal & vibration anomaly detection in Python, maintenance contracts, and plant sector health marts.",
        "nodes": [
            {
                "key": "raw_sensors",
                "name": "raw_turbine_sensors",
                "node_type": "ingestion",
                "subtype": "synthetic",
                "layer": "bronze",
                "owner": "iot-ops",
                "description": "High-frequency turbine temperature, vibration, RPM, and power output telemetry.",
                "tags": ["iot", "telemetry", "bronze"],
                "config": {"dataset": "iot_sensors", "batch_size": 220, "seed": 99, "outlier_rate": 0.05},
                "x": 100,
                "y": 240,
            },
            {
                "key": "stg_sensors_clean",
                "name": "stg_turbine_clean",
                "node_type": "sql",
                "subtype": "smelter",
                "layer": "silver",
                "owner": "iot-eng",
                "description": "Imputes missing temperatures with zone averages and computes thermal efficiency ratio.",
                "tags": ["silver", "iot"],
                "config": {"materialization": "table"},
                "code": """SELECT
  reading_id,
  machine_id,
  plant_zone,
  ROUND(COALESCE(temperature_c, 74.0), 2) AS temperature_c,
  vibration_mm_s,
  power_kw,
  rpm,
  ROUND(power_kw / MAX(COALESCE(temperature_c, 74.0), 1.0), 3) AS kw_per_deg_c,
  recorded_at
FROM {{ ref('raw_turbine_sensors') }}""",
                "x": 400,
                "y": 240,
            },
            {
                "key": "py_predictive_maint",
                "name": "py_predictive_maintenance",
                "node_type": "python",
                "subtype": "refinery",
                "layer": "silver",
                "owner": "reliability-ml",
                "description": "Computes per-turbine failure probability & maintenance urgency index from thermal and harmonic vibration stress.",
                "tags": ["python", "predictive-maintenance"],
                "config": {"load_mode": "replace"},
                "code": """def transform(ctx):
    tbl = ctx.input("stg_turbine_clean")
    by_machine = tbl.group_by("machine_id")
    out = []
    critical = 0
    for mid, grp in sorted(by_machine.items()):
        max_temp = max(float(r["temperature_c"]) for r in grp)
        max_vib = max(float(r["vibration_mm_s"]) for r in grp)
        avg_kw = statistics.mean(float(r["power_kw"]) for r in grp)
        health = 100.0
        if max_temp > 95:
            health -= (max_temp - 95) * 1.8
        if max_vib > 5.0:
            health -= (max_vib - 5.0) * 9.0
        health = round(max(0.0, min(100.0, health)), 1)
        state = "CRITICAL" if health < 45 else ("DEGRADED" if health < 75 else "OPTIMAL")
        if state == "CRITICAL":
            critical += 1
        out.append({
            "machine_id": mid,
            "plant_zone": grp[0]["plant_zone"],
            "readings": len(grp),
            "max_temp_c": round(max_temp, 1),
            "max_vibration": round(max_vib, 2),
            "avg_power_kw": round(avg_kw, 1),
            "health_index": health,
            "state": state,
        })
    ctx.log(f"Evaluated {len(out)} turbines: {critical} CRITICAL maintenance alerts.")
    ctx.metric("critical_turbines", critical)
    return out
""",
                "x": 700,
                "y": 240,
            },
            {
                "key": "qg_turbine_sla",
                "name": "qg_turbine_health_contract",
                "node_type": "quality",
                "subtype": "contract",
                "layer": "ops",
                "owner": "iot-ops",
                "description": "Ensures health index bounds [0,100] and complete machine fleet coverage.",
                "tags": ["contract", "iot"],
                "config": {
                    "checks": [
                        {"name": "health_bounds", "type": "range", "column": "health_index", "min": 0, "max": 100, "severity": "block"},
                        {"name": "machine_unique", "type": "unique", "column": "machine_id", "severity": "block"},
                    ]
                },
                "x": 1000,
                "y": 240,
            },
            {
                "key": "mart_zone_health",
                "name": "mart_plant_zone_health",
                "node_type": "sql",
                "subtype": "mart",
                "layer": "gold",
                "owner": "plant-director",
                "description": "Plant sector summary of power output, thermal peaks, and critical turbine counts.",
                "tags": ["gold", "iot"],
                "config": {"materialization": "table"},
                "code": """SELECT
  plant_zone,
  COUNT(*) AS turbines_count,
  ROUND(AVG(health_index), 1) AS avg_health_index,
  ROUND(SUM(avg_power_kw), 1) AS total_power_kw,
  SUM(CASE WHEN state = 'CRITICAL' THEN 1 ELSE 0 END) AS critical_units
FROM {{ ref('qg_turbine_health_contract') }}
GROUP BY plant_zone
ORDER BY avg_health_index ASC""",
                "x": 1300,
                "y": 240,
            },
            {
                "key": "sink_iot_csv",
                "name": "sink_fleet_dispatch_csv",
                "node_type": "sink",
                "subtype": "csv",
                "layer": "gold",
                "owner": "iot-ops",
                "description": "Exports plant zone maintenance dispatch report as CSV.",
                "tags": ["export", "csv"],
                "config": {"format": "csv"},
                "x": 1580,
                "y": 240,
            },
        ],
        "edges": [
            ("raw_sensors", "stg_sensors_clean", "telemetry"),
            ("stg_sensors_clean", "py_predictive_maint", "clean"),
            ("py_predictive_maint", "qg_turbine_sla", "health"),
            ("qg_turbine_sla", "mart_zone_health", "verified"),
            ("mart_zone_health", "sink_iot_csv", "dispatch"),
        ],
    },
    "fintech_ledger": {
        "id": "fintech_ledger",
        "name": "Meridian Real-Time Ledger & AML Engine",
        "description": "Financial transaction ledger ingestion with masked card PAN governance, Python AML offshore risk scoring, compliance gates, and regulatory reporting.",
        "nodes": [
            {
                "key": "raw_ledger",
                "name": "raw_ledger_txns",
                "node_type": "ingestion",
                "subtype": "synthetic",
                "layer": "bronze",
                "owner": "core-banking",
                "description": "Real-time multi-currency ledger entries with counterparties and masked card PANs.",
                "tags": ["fintech", "pii", "bronze"],
                "config": {"dataset": "fintech_ledger", "batch_size": 180, "seed": 2026, "outlier_rate": 0.04},
                "x": 100,
                "y": 240,
            },
            {
                "key": "stg_ledger_fx",
                "name": "stg_ledger_normalized",
                "node_type": "sql",
                "subtype": "smelter",
                "layer": "silver",
                "owner": "treasury-eng",
                "description": "Normalizes multi-currency flows to signed USD deltas.",
                "tags": ["silver", "fx"],
                "config": {"materialization": "table"},
                "code": """SELECT
  tx_id,
  account_id,
  counterparty,
  direction,
  ROUND(amount_usd * CASE currency WHEN 'EUR' THEN 1.09 WHEN 'GBP' THEN 1.27 ELSE 1.0 END, 2) AS usd_equiv,
  CASE WHEN direction = 'debit' THEN -amount_usd ELSE amount_usd END AS signed_amount,
  currency,
  country_code,
  card_pan_masked,
  tx_ts
FROM {{ ref('raw_ledger_txns') }}""",
                "x": 400,
                "y": 240,
            },
            {
                "key": "py_aml_engine",
                "name": "py_aml_risk_engine",
                "node_type": "python",
                "subtype": "refinery",
                "layer": "silver",
                "owner": "compliance-ml",
                "description": "Flags high-value wire/crypto/offshore AML triggers and calculates account exposure.",
                "tags": ["python", "aml", "compliance"],
                "config": {"load_mode": "replace"},
                "code": """def transform(ctx):
    txns = ctx.input("stg_ledger_normalized")
    out = []
    flagged = 0
    for r in txns:
        amt = float(r["usd_equiv"] or 0)
        score = 5
        reasons = []
        if amt >= 10000:
            score += 45
            reasons.append("CTR_THRESHOLD")
        if r.get("country_code") in ("KY",):
            score += 35
            reasons.append("OFFSHORE_JURISDICTION")
        if r.get("counterparty") in ("CRYPTO-RAMP", "WIRE-INTL"):
            score += 20
            reasons.append("HIGH_RISK_RAIL")
        score = min(100, score)
        sar = 1 if score >= 60 else 0
        flagged += sar
        out.append({
            "tx_id": r["tx_id"],
            "account_id": r["account_id"],
            "counterparty": r["counterparty"],
            "country_code": r["country_code"],
            "usd_equiv": amt,
            "aml_score": score,
            "sar_flag": sar,
            "reasons": ",".join(reasons) or "CLEAR",
        })
    ctx.log(f"Screened {len(out)} ledger transactions: {flagged} SAR escalations.")
    ctx.metric("sar_escalations", flagged)
    return out
""",
                "x": 700,
                "y": 240,
            },
            {
                "key": "qg_aml_gate",
                "name": "qg_compliance_gate",
                "node_type": "quality",
                "subtype": "contract",
                "layer": "ops",
                "owner": "compliance-ml",
                "description": "Verifies unique transaction IDs and valid AML scoring range.",
                "tags": ["compliance", "contract"],
                "config": {
                    "checks": [
                        {"name": "tx_id_unique", "type": "unique", "column": "tx_id", "severity": "block"},
                        {"name": "aml_score_range", "type": "range", "column": "aml_score", "min": 0, "max": 100, "severity": "block"},
                    ]
                },
                "x": 1000,
                "y": 240,
            },
            {
                "key": "mart_aml_summary",
                "name": "mart_aml_exposure",
                "node_type": "sql",
                "subtype": "mart",
                "layer": "gold",
                "owner": "compliance-officer",
                "description": "Regulatory exposure rollup by country & payment rail.",
                "tags": ["gold", "regulatory"],
                "config": {"materialization": "table"},
                "code": """SELECT
  country_code,
  counterparty,
  COUNT(*) AS txn_count,
  ROUND(SUM(usd_equiv), 2) AS total_volume_usd,
  SUM(sar_flag) AS sar_flagged_count,
  ROUND(AVG(aml_score), 1) AS avg_aml_score
FROM {{ ref('qg_compliance_gate') }}
GROUP BY country_code, counterparty
ORDER BY sar_flagged_count DESC, total_volume_usd DESC""",
                "x": 1300,
                "y": 240,
            },
            {
                "key": "sink_reg_report",
                "name": "sink_regulatory_export",
                "node_type": "sink",
                "subtype": "ndjson",
                "layer": "gold",
                "owner": "compliance-officer",
                "description": "NDJSON regulatory filing bundle.",
                "tags": ["export", "ndjson"],
                "config": {"format": "ndjson"},
                "x": 1580,
                "y": 240,
            },
        ],
        "edges": [
            ("raw_ledger", "stg_ledger_fx", "ledger"),
            ("stg_ledger_fx", "py_aml_engine", "usd"),
            ("py_aml_engine", "qg_aml_gate", "screened"),
            ("qg_aml_gate", "mart_aml_summary", "verified"),
            ("mart_aml_summary", "sink_reg_report", "filing"),
        ],
    },
}


def load_blueprint_into_env(
    store: MetaStore,
    workspace_id: str,
    env: str,
    blueprint_id: str,
) -> dict[str, Any]:
    bp = BLUEPRINTS.get(blueprint_id)
    if not bp:
        raise ValueError(f"Unknown blueprint '{blueprint_id}'.")

    key_to_id: dict[str, str] = {}
    nodes_to_create: list[dict[str, Any]] = []
    for n in bp["nodes"]:
        nid = new_id(f"nd_{env[:1]}")
        key_to_id[n["key"]] = nid
        nodes_to_create.append({**n, "id": nid})

    edges_to_create: list[dict[str, Any]] = []
    for src_key, tgt_key, label in bp["edges"]:
        edges_to_create.append(
            {
                "id": new_id(f"ed_{env[:1]}"),
                "source_id": key_to_id[src_key],
                "target_id": key_to_id[tgt_key],
                "label": label,
            }
        )

    store.replace_env_graph(workspace_id, env, nodes_to_create, edges_to_create)
    return {"blueprint_id": blueprint_id, "nodes_count": len(nodes_to_create), "edges_count": len(edges_to_create)}
