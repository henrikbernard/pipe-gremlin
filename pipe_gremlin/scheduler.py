"""Background cron & interval orchestrator scheduler."""

from __future__ import annotations

import threading
from datetime import datetime, timedelta, timezone
from typing import Any

from .db import MetaStore
from .engine import ExecutionEngine


def _cron_field_matches(field: str, value: int, is_dow: bool = False) -> bool:
    field = field.strip()
    if field == "*":
        return True
    for part in field.split(","):
        if "/" in part:
            base, step_s = part.split("/", 1)
            step = max(1, int(step_s))
            if base == "*":
                if value % step == 0:
                    return True
            elif "-" in base:
                lo, hi = [int(x) for x in base.split("-", 1)]
                if is_dow and hi == 7 and value == 0:
                    return True
                if lo <= value <= hi and (value - lo) % step == 0:
                    return True
            else:
                lo = int(base)
                if value >= lo and (value - lo) % step == 0:
                    return True
        elif "-" in part:
            lo, hi = [int(x) for x in part.split("-", 1)]
            if is_dow and hi == 7 and value == 0:
                return True
            if lo <= value <= hi:
                return True
        else:
            v = int(part)
            if is_dow and v == 7:
                v = 0
            if v == value:
                return True
    return False


def cron_matches(expr: str, dt: datetime) -> bool:
    """Evaluate standard 5-field cron expression (min hour dom month dow)."""
    parts = expr.strip().split()
    if len(parts) != 5:
        return False
    try:
        return (
            _cron_field_matches(parts[0], dt.minute)
            and _cron_field_matches(parts[1], dt.hour)
            and _cron_field_matches(parts[2], dt.day)
            and _cron_field_matches(parts[3], dt.month)
            and _cron_field_matches(parts[4], (dt.weekday() + 1) % 7, is_dow=True)
        )
    except ValueError:
        return False


class FactoryScheduler:
    """Runs enabled cron and interval schedules in a clean daemon thread."""

    def __init__(self, store: MetaStore, engine: ExecutionEngine, poll_sec: float = 2.0) -> None:
        self.store = store
        self.engine = engine
        self.poll_sec = poll_sec
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._last_cron_minute: dict[str, str] = {}

    def start(self) -> None:
        if self._thread and self._thread.is_alive():
            return
        self._stop.clear()
        self._thread = threading.Thread(target=self._loop, name="pg-scheduler", daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._thread:
            self._thread.join(timeout=3.0)

    def _loop(self) -> None:
        while not self._stop.is_set():
            try:
                self.tick()
            except Exception:
                pass
            self._stop.wait(self.poll_sec)

    def tick(self) -> list[str]:
        """Evaluate all enabled schedules once; returns IDs of triggered schedules."""
        now = datetime.now(timezone.utc)
        triggered: list[str] = []
        for sch in self.store.list_all_enabled_schedules():
            try:
                should_run = False
                next_at: str | None = None

                if sch["cron_expr"]:
                    min_key = now.strftime("%Y-%m-%d %H:%M")
                    if cron_matches(sch["cron_expr"], now) and self._last_cron_minute.get(sch["id"]) != min_key:
                        self._last_cron_minute[sch["id"]] = min_key
                        should_run = True
                        next_at = (now + timedelta(minutes=1)).isoformat(timespec="seconds").replace("+00:00", "Z")
                elif sch["interval_seconds"] and sch["interval_seconds"] >= 5:
                    last_s = sch.get("last_run_at")
                    if not last_s:
                        should_run = True
                    else:
                        last_dt = datetime.fromisoformat(last_s.replace("Z", "+00:00"))
                        if (now - last_dt).total_seconds() >= sch["interval_seconds"]:
                            should_run = True
                    next_at = (now + timedelta(seconds=sch["interval_seconds"])).isoformat(timespec="seconds").replace("+00:00", "Z")

                if should_run:
                    triggered.append(sch["id"])
                    now_iso = now.isoformat(timespec="milliseconds").replace("+00:00", "Z")
                    self.store.update_schedule(sch["id"], {"last_run_at": now_iso, "next_run_at": next_at})
                    targets = sch.get("target_node_ids") or None
                    scope = "both" if targets else "all"
                    self.engine.execute_factory(
                        workspace_id=sch["workspace_id"],
                        env=sch["env"],
                        trigger_type="schedule",
                        triggered_by=f"schedule:{sch['name']}",
                        target_node_ids=targets,
                        scope=scope,
                        async_run=True,
                    )
            except Exception:
                continue
        return triggered
