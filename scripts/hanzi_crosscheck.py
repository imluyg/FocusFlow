#!/usr/bin/env python3
"""FocusFlow 与 水杉输入法 的今日汉字计数只读对照器（仅标准库）。

用途：按固定间隔只读查询两个应用的聚合计数，重点观察增量是否同步：
  FocusFlow: focusflow_hanzi.db 的 hanzi_counts（只算 Unicode Han 汉字）
  水杉输入法: stats.db 的 stats_daily.cjk（水杉的“汉字”分类）
水杉 stats_daily 的 total 还含 latin/digit/punct/other，不拿来和 FocusFlow 的汉字数直接比较。
本脚本只读取日期、计数和分类；不读取/保存任何原文、窗口标题、按键序列、剪贴板或输入法候选。
所有 SQLite 连接均为 mode=ro + query_only；不修改任何业务库。

用法：
  python scripts/hanzi_crosscheck.py --self-test
  python scripts/hanzi_crosscheck.py --once --focusflow-db <focusflow_hanzi.db> --shuishan-db <stats.db>
  python scripts/hanzi_crosscheck.py --label 日常对照 --focusflow-db <focusflow_hanzi.db> \
      --shuishan-db <stats.db> --out-dir logs/hanzi-crosscheck/<时间戳> --duration-min 480
停止：在输出目录写入 stop.flag（默认即 <out-dir>/stop.flag），或等待 --duration-min 到期。
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sqlite3
import sys
import tempfile
import time
from contextlib import closing, contextmanager
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Any, Callable
from urllib.parse import quote

DEFAULT_POLL_MS = 1000
DEFAULT_SETTLE_MS = 5000
DEFAULT_DURATION_MIN = 480.0
DEFAULT_STATUS_EVERY_SEC = 2.0
DEFAULT_HEARTBEAT_SEC = 30.0
POLL_MIN_MS = 100


def iso_now() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def local_day() -> str:
    return datetime.now().strftime("%Y-%m-%d")


def day_key_of(day: str) -> int:
    return int(day.replace("-", ""))


def write_json_atomic(path: Path, obj: Any) -> None:
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, path)


def append_jsonl(path: Path, obj: dict[str, Any]) -> None:
    with path.open("a", encoding="utf-8", newline="\n") as f:
        f.write(json.dumps(obj, ensure_ascii=False, separators=(",", ":")) + "\n")


@contextmanager
def writable(path: Path):
    conn = sqlite3.connect(path)
    try:
        with conn:
            yield conn
    finally:
        conn.close()


def open_ro(path: Path) -> sqlite3.Connection:
    if not path.is_file():
        raise FileNotFoundError(f"找不到只读数据库：{path}")
    uri_path = quote(str(path.resolve()).replace("\\", "/"), safe="/:")
    conn = sqlite3.connect(f"file:{uri_path}?mode=ro", uri=True, timeout=0.25)
    try:
        conn.execute("PRAGMA query_only=ON")
        conn.execute("PRAGMA busy_timeout=250")
    except Exception:
        conn.close()
        raise
    return conn


@dataclass(frozen=True)
class Sample:
    day: str
    ff_total: int
    sh_cjk: int = 0
    sh_latin: int = 0
    sh_digit: int = 0
    sh_punct: int = 0
    sh_other: int = 0
    sh_row_present: bool = False

    @property
    def sh_total(self) -> int:
        return self.sh_cjk + self.sh_latin + self.sh_digit + self.sh_punct + self.sh_other

    @property
    def gap(self) -> int:
        return self.ff_total - self.sh_cjk

    def as_dict(self) -> dict[str, Any]:
        return {
            "day": self.day,
            "ff_total": self.ff_total,
            "sh_cjk": self.sh_cjk,
            "sh_non_cjk": self.sh_total - self.sh_cjk,
            "sh_total": self.sh_total,
            "sh_categories": {
                "cjk": self.sh_cjk,
                "latin": self.sh_latin,
                "digit": self.sh_digit,
                "punct": self.sh_punct,
                "other": self.sh_other,
            },
            "sh_row_present": self.sh_row_present,
            "gap": self.gap,
        }


def read_sample(ff_db: Path, sh_db: Path, day: str) -> Sample:
    with closing(open_ro(ff_db)) as conn:
        row = conn.execute(
            "SELECT COALESCE(SUM(count), 0) FROM hanzi_counts WHERE day = ?", (day,)
        ).fetchone()
    ff_total = int(row[0]) if row and row[0] is not None else 0
    if ff_total < 0:
        raise ValueError(f"FocusFlow 汉字总数为负：{ff_total}")

    with closing(open_ro(sh_db)) as conn:
        row = conn.execute(
            "SELECT cjk, latin, digit, punct, other FROM stats_daily WHERE day_key = ?",
            (day_key_of(day),),
        ).fetchone()
    if row is None:
        return Sample(day=day, ff_total=ff_total)
    vals = [int(v) for v in row]
    if any(v < 0 for v in vals):
        raise ValueError(f"水杉当日计数含负数：{vals}")
    return Sample(
        day=day,
        ff_total=ff_total,
        sh_cjk=vals[0],
        sh_latin=vals[1],
        sh_digit=vals[2],
        sh_punct=vals[3],
        sh_other=vals[4],
        sh_row_present=True,
    )


class Crosscheck:
    """纯状态机：输入累计样本与单调时钟，输出事件、状态与结论。"""

    def __init__(self, settle_sec: float, label: str = "") -> None:
        self.settle_sec = max(0.0, settle_sec)
        self.label = label
        self.baseline: Sample | None = None
        self.latest: Sample | None = None
        self.previous: Sample | None = None
        self.day: str | None = None
        self.day_rollovers = 0
        self.pending: dict[str, Any] | None = None
        self.persistent = False
        self.episodes: list[dict[str, Any]] = []
        self.samples = 0
        self.changes = 0
        self.read_errors = 0
        self.consecutive_errors = 0
        self.persistent_alerts = 0
        self.decreased_alerts = 0
        self.peak_abs_gap_drift = 0
        self.last_error = ""
        self.last_error_at = ""
        self._last_error_log_mono: float | None = None

    def observe(self, now_mono: float, now_iso: str, sample: Sample) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []

        def ev(_kind: str, **fields: Any) -> None:
            d: dict[str, Any] = {"ts": now_iso, "event": _kind}
            d.update(fields)
            out.append(d)

        self.samples += 1
        self.consecutive_errors = 0
        self.latest = sample

        if self.baseline is None or self.day != sample.day:
            if self.day is not None:
                self.day_rollovers += 1
                ev("day_rollover", old_day=self.day, new_day=sample.day)
            self.day = sample.day
            self.baseline = sample
            self.previous = sample
            self.pending = None
            self.persistent = False
            ev("baseline", baseline=sample.as_dict(), baseline_gap=sample.gap)
            return out

        prev = self.previous
        assert prev is not None
        decreased = (
            sample.ff_total < prev.ff_total
            or sample.sh_cjk < prev.sh_cjk
            or sample.sh_latin < prev.sh_latin
            or sample.sh_digit < prev.sh_digit
            or sample.sh_punct < prev.sh_punct
            or sample.sh_other < prev.sh_other
        )
        if decreased:
            self.decreased_alerts += 1
            ev(
                "alert",
                kind="source_decreased",
                previous=prev.as_dict(),
                current=sample.as_dict(),
                note="同一本地日期内累计计数变小，可能是清理/重置/换库；基线已重建",
            )
            self.pending = None
            self.persistent = False
            self.baseline = sample
            self.previous = sample
            return out

        if sample != prev:
            self.changes += 1
            self.previous = sample
            d_ff = sample.ff_total - prev.ff_total
            d_cjk = sample.sh_cjk - prev.sh_cjk
            d_total = sample.sh_total - prev.sh_total
            drift = sample.gap - self.baseline.gap
            self.peak_abs_gap_drift = max(self.peak_abs_gap_drift, abs(drift))
            ev(
                "change",
                d_ff=d_ff,
                d_sh_cjk=d_cjk,
                d_sh_non_cjk=d_total - d_cjk,
                d_sh_total=d_total,
                ff_total=sample.ff_total,
                sh_cjk=sample.sh_cjk,
                sh_total=sample.sh_total,
                gap=sample.gap,
                gap_drift=drift,
            )
            if drift != 0:
                if self.pending is None:
                    self.pending = {
                        "started_mono": now_mono,
                        "started_at": now_iso,
                        "peak_abs": abs(drift),
                        "had_persistent": False,
                        "resolved": False,
                    }
                    self.episodes.append(self.pending)
                    ev(
                        "gap_pending",
                        gap_drift=drift,
                        baseline_gap=self.baseline.gap,
                        current_gap=sample.gap,
                        settle_ms=int(self.settle_sec * 1000),
                    )
                else:
                    self.pending["peak_abs"] = max(self.pending["peak_abs"], abs(drift))
            elif self.pending is not None:
                p = self.pending
                duration_ms = int((now_mono - p["started_mono"]) * 1000)
                p["ended_at"] = now_iso
                p["duration_ms"] = duration_ms
                p["resolved"] = True
                ev(
                    "gap_recovered",
                    duration_ms=duration_ms,
                    peak_abs=p["peak_abs"],
                    had_persistent=p["had_persistent"],
                    gap=sample.gap,
                    baseline_gap=self.baseline.gap,
                )
                self.pending = None
                self.persistent = False

        drift = sample.gap - self.baseline.gap
        if drift != 0 and self.pending is not None and not self.persistent:
            elapsed = now_mono - self.pending["started_mono"]
            if elapsed >= self.settle_sec:
                self.persistent = True
                self.pending["had_persistent"] = True
                self.persistent_alerts += 1
                ev(
                    "alert",
                    kind="gap_persisted",
                    gap_drift=drift,
                    baseline_gap=self.baseline.gap,
                    current_gap=sample.gap,
                    elapsed_ms=int(elapsed * 1000),
                    settle_ms=int(self.settle_sec * 1000),
                    ff_total=sample.ff_total,
                    sh_cjk=sample.sh_cjk,
                    note="差值偏离基线且超过复核窗口；请检查是否有应用文本变化被计入、或水杉统计未写入",
                )
        return out

    def observe_error(self, now_mono: float, now_iso: str, message: str) -> list[dict[str, Any]]:
        self.read_errors += 1
        self.consecutive_errors += 1
        self.last_error = message
        self.last_error_at = now_iso
        if self._last_error_log_mono is not None and now_mono - self._last_error_log_mono < 30.0:
            return []
        self._last_error_log_mono = now_mono
        return [{"ts": now_iso, "event": "read_error", "consecutive": self.consecutive_errors, "message": message}]

    def drift(self) -> int:
        if self.baseline is None or self.latest is None:
            return 0
        return self.latest.gap - self.baseline.gap

    def status_code(self) -> str:
        if self.baseline is None:
            return "waiting"
        if self.consecutive_errors > 0:
            return "read_error"
        if self.persistent:
            return "gap_persistent"
        if self.pending is not None:
            return "gap_pending"
        return "ok"

    def note(self) -> str:
        code = self.status_code()
        if code == "waiting":
            return "等待首个只读样本"
        if code == "read_error":
            return f"本次读取失败：{self.last_error}"
        assert self.baseline is not None and self.latest is not None
        drift = self.drift()
        if code == "gap_persistent":
            return f"累计差值与基线相差 {drift:+d} 字，已超过复核窗口，需要排查"
        if code == "gap_pending":
            return f"累计差值暂时变为 {drift:+d} 字，等待水杉统计落盘后复核"
        base_gap = self.baseline.gap
        prefix = f"基线已有 {base_gap:+d} 字历史差额；" if base_gap != 0 else "基线差值为 0；"
        return prefix + "启动后 FocusFlow 与 水杉汉字分类 同步增长，差值与基线保持不变"

    def status_payload(self, state: str, now_mono: float, now_iso: str, started_mono: float, started_at: str) -> dict[str, Any]:
        base = self.baseline
        cur = self.latest
        return {
            "state": state,
            "label": self.label,
            "started_at": started_at,
            "updated_at": now_iso,
            "elapsed_sec": round(max(0.0, now_mono - started_mono), 1),
            "day": self.day,
            "status": self.status_code(),
            "note": self.note(),
            "baseline_gap": base.gap if base else None,
            "current_gap": cur.gap if cur else None,
            "gap_drift": self.drift() if base and cur else None,
            "baseline": base.as_dict() if base else None,
            "latest": cur.as_dict() if cur else None,
            "since_baseline": ({
                "ff_delta": cur.ff_total - base.ff_total,
                "sh_cjk_delta": cur.sh_cjk - base.sh_cjk,
                "sh_non_cjk_delta": (cur.sh_total - cur.sh_cjk) - (base.sh_total - base.sh_cjk),
            } if base and cur else None),
            "samples": self.samples,
            "changes": self.changes,
            "read_errors": self.read_errors,
            "consecutive_errors": self.consecutive_errors,
            "last_error": self.last_error or None,
            "last_error_at": self.last_error_at or None,
            "pending_gap": self.pending is not None,
            "persistent_gap_alert": self.persistent,
            "persistent_alerts": self.persistent_alerts,
            "decreased_alerts": self.decreased_alerts,
            "peak_abs_gap_drift": self.peak_abs_gap_drift,
        }

    def summary_payload(self, stop_reason: str, started_at: str, ended_at: str, duration_sec: float, poll_ms: int, settle_ms: int) -> dict[str, Any]:
        base = self.baseline
        cur = self.latest
        episodes = []
        for p in self.episodes:
            episodes.append({k: p[k] for k in ("started_at", "peak_abs", "had_persistent", "resolved") if k in p} | {k: p[k] for k in ("ended_at", "duration_ms") if k in p})
        unresolved = sum(1 for p in self.episodes if not p.get("resolved"))
        if self.changes == 0:
            verdict = "no_change"
        elif self.persistent_alerts > 0 or unresolved > 0 or self.decreased_alerts > 0:
            verdict = "needs_review"
        elif self.episodes:
            verdict = "transient_recovered"
        else:
            verdict = "consistent"
        return {
            "label": self.label,
            "started_at": started_at,
            "ended_at": ended_at,
            "duration_sec": round(duration_sec, 1),
            "stop_reason": stop_reason,
            "day_rollovers": self.day_rollovers,
            "poll_ms": poll_ms,
            "settle_ms": settle_ms,
            "verdict": verdict,
            "baseline": base.as_dict() if base else None,
            "final": cur.as_dict() if cur else None,
            "since_baseline": ({
                "ff_delta": cur.ff_total - base.ff_total,
                "sh_cjk_delta": cur.sh_cjk - base.sh_cjk,
                "sh_non_cjk_delta": (cur.sh_total - cur.sh_cjk) - (base.sh_total - base.sh_cjk),
                "sh_total_delta": cur.sh_total - base.sh_total,
            } if base and cur else None),
            "baseline_gap": base.gap if base else None,
            "final_gap": cur.gap if cur else None,
            "final_gap_drift": self.drift() if base and cur else None,
            "peak_abs_gap_drift": self.peak_abs_gap_drift,
            "samples": self.samples,
            "changes": self.changes,
            "raw_gap_episodes": len(self.episodes),
            "persistent_alerts": self.persistent_alerts,
            "unresolved_episodes": unresolved,
            "decreased_alerts": self.decreased_alerts,
            "read_errors": self.read_errors,
            "episodes": episodes,
        }


VERDICT_TEXT = {
    "consistent": "观测期间步调一致：每一次观测到的增长两边增量相同，累计差值始终保持在基线值。",
    "transient_recovered": "观测期间出现过短暂差值，但都在复核窗口内恢复；没有持续偏离。",
    "needs_review": "观测期间出现持续偏离、累计减少或结束时仍未恢复的差值，需要结合事件与数据库排查。",
    "no_change": "观测期间两边都没有新增计数，无法检验增量；可正常打一段纯中文后再看。",
}


def render_report(summary: dict[str, Any], out_dir: str) -> str:
    base = summary.get("baseline") or {}
    fin = summary.get("final") or {}
    delta = summary.get("since_baseline") or {}
    lines = [
        "# FocusFlow × 水杉汉字计数对照报告",
        "",
        f"- 标签：{summary.get('label', '')}",
        f"- 开始：{summary.get('started_at')}；结束：{summary.get('ended_at')}；时长：{summary.get('duration_sec')} 秒",
        f"- 停止原因：{summary.get('stop_reason')}；采样 {summary.get('samples')} 次；观测到变化 {summary.get('changes')} 次；读取失败 {summary.get('read_errors')} 次",
        f"- 采样间隔：{summary.get('poll_ms')} ms；差值复核窗口：{summary.get('settle_ms')} ms",
        f"- 事件记录：{out_dir}/events.jsonl；机器汇总：{out_dir}/summary.json",
        "",
        "## 结论",
        "",
        VERDICT_TEXT.get(summary.get("verdict"), str(summary.get("verdict"))),
        "",
        "## 读数的含义",
        "",
        "- FocusFlow：只算 Han 汉字（Unicode Script=Han），不含字母、数字、标点。",
        "- 水杉汉字分类：stats_daily.cjk；只和 FocusFlow 的这一项比。",
        "- 水杉 total 还含 latin + digit + punct + other，非汉字增加是正常输入，不参与差值判定。",
        "",
        "| 项目 | 基线 | 结束 | 增量 |",
        "|---|---:|---:|---:|",
        f"| FocusFlow 今日汉字 | {base.get('ff_total', '—')} | {fin.get('ff_total', '—')} | {delta.get('ff_delta', '—')} |",
        f"| 水杉汉字分类 cjk | {base.get('sh_cjk', '—')} | {fin.get('sh_cjk', '—')} | {delta.get('sh_cjk_delta', '—')} |",
        f"| 水杉非汉字（字母/数字/标点/其他） | {base.get('sh_non_cjk', '—')} | {fin.get('sh_non_cjk', '—')} | {delta.get('sh_non_cjk_delta', '—')} |",
        f"| 差值（FocusFlow − 水杉 cjk） | {summary.get('baseline_gap')} | {summary.get('final_gap')} | 漂移 {summary.get('final_gap_drift'):+d} |",
        "",
        f"- 基线差值：{summary.get('baseline_gap')} 字。它发生在本次启动或跨日重建基线之前，本脚本不把它算作观测期间的漂移；若不为 0，仅凭本次会话无法判断这 {abs(summary.get('baseline_gap', 0))} 字历史差额归谁。",
        f"- 跨本地零点次数：{summary.get('day_rollovers', 0)}（跨日后自动以新一天的首个样本重建基线；上表的基线/结束属于最后一个本地日期，之前的数值保留在 events.jsonl）。",
        f"- 检测到的长采样间隔（可能由睡眠/挂起/系统卡顿造成）：{len(summary.get('long_gaps') or [])} 次，共 {round(sum((g.get('seconds') or 0) for g in (summary.get('long_gaps') or [])), 1)} 秒；恢复后自动继续。",
        f"- 观测期间最大绝对漂移：{summary.get('peak_abs_gap_drift')} 字。",
        f"- 短暂差值次数：{summary.get('raw_gap_episodes')}；持续告警次数：{summary.get('persistent_alerts')}；结束未恢复：{summary.get('unresolved_episodes')}；累计减少告警：{summary.get('decreased_alerts')}。",
        "",
        "## 差值片段",
        "",
    ]
    eps = summary.get("episodes") or []
    if not eps:
        lines.append("没有出现任何差值片段。")
    else:
        lines += ["| 开始 | 恢复/结束 | 持续毫秒 | 峰值绝对漂移 | 是否持续告警 | 是否恢复 |", "|---|---|---:|---:|---|---|"]
        for e in eps:
            lines.append(f"| {e.get('started_at')} | {e.get('ended_at', '（未恢复）')} | {e.get('duration_ms', '—')} | {e.get('peak_abs')} | {'是' if e.get('had_persistent') else '否'} | {'是' if e.get('resolved') else '否'} |")
    lines += [
        "",
        "## 边界",
        "",
        "- 只读聚合计数，不读取任何原文；只能判断“两边累计增量是否同步”，不能证明某一笔字在语义上是什么。",
        "- 水杉 stats.db 可能用 WAL 暂存最新计数；本脚本用只读连接直接读取当前可见值，不写、不 checkpoint、不更改水杉统计开关。",
        "- 统计延迟与切换瞬间的边界可能造成短暂漂移；默认持续超过 5 秒才告警。",
        "- 基线已有历史差额时，本报告只验证启动后的增量；整日累计若要求严格一致，需额外对账或从当日零点起监控。",
        "",
    ]
    return "\n".join(lines)


def cmd_once(args: argparse.Namespace) -> int:
    if not args.focusflow_db or not args.shuishan_db:
        print("--once 需要 --focusflow-db 和 --shuishan-db", file=sys.stderr)
        return 2
    day = local_day()
    try:
        sample = read_sample(Path(args.focusflow_db), Path(args.shuishan_db), day)
    except Exception as exc:
        print(json.dumps({"ok": False, "error": f"{type(exc).__name__}: {exc}"}, ensure_ascii=False))
        return 2
    payload = {"ok": True, "at": iso_now(), "sample": sample.as_dict(), "note": "基线差值 = FocusFlow 今日汉字 − 水杉今日 cjk；水杉 total 含非汉字"}
    print(json.dumps(payload, ensure_ascii=False, indent=2))
    return 0


def _print_event(event: dict[str, Any]) -> None:
    if event["event"] in {"baseline", "gap_pending", "gap_recovered", "alert", "day_rollover", "long_gap", "read_error", "start", "stop"}:
        print("[HANZI-CROSSCHECK] " + json.dumps(event, ensure_ascii=False, separators=(",", ":")), flush=True)


def run_monitor(args: argparse.Namespace) -> int:
    if not args.focusflow_db or not args.shuishan_db or not args.out_dir:
        print("监测模式需要 --focusflow-db、--shuishan-db 和 --out-dir", file=sys.stderr)
        return 2
    poll_ms = max(POLL_MIN_MS, int(args.poll_ms))
    settle_ms = max(0, int(args.settle_ms))
    poll_sec = poll_ms / 1000.0
    ff_db = Path(args.focusflow_db)
    sh_db = Path(args.shuishan_db)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    events_path = out_dir / "events.jsonl"
    stop_file = Path(args.stop_file) if args.stop_file else out_dir / "stop.flag"
    started_mono = time.monotonic()
    started_at = iso_now()
    state = Crosscheck(settle_ms / 1000.0, args.label)

    def sink(event: dict[str, Any]) -> None:
        append_jsonl(events_path, event)
        _print_event(event)

    sink({"ts": started_at, "event": "start", "label": args.label, "poll_ms": poll_ms, "settle_ms": settle_ms, "duration_min": args.duration_min, "focusflow_db": str(ff_db), "shuishan_db": str(sh_db)})
    deadline = None if float(args.duration_min) <= 0 else started_mono + float(args.duration_min) * 60.0
    long_gaps: list[dict[str, Any]] = []
    last_loop_mono = started_mono
    last_status = -1e9
    last_heartbeat = started_mono
    last_day = local_day()
    stop_reason = "unknown"
    baseline_written = False

    while True:
        now_mono = time.monotonic()
        now_iso = iso_now()
        gap_sec = now_mono - last_loop_mono
        last_loop_mono = now_mono
        if gap_sec > max(10.0, poll_sec * 5):
            gap_event = {"ts": now_iso, "event": "long_gap", "seconds": round(gap_sec, 1), "note": "采样间隔显著变长（可能睡眠/挂起/卡顿）；恢复后继续，用恢复后的累计快照比较"}
            long_gaps.append(gap_event)
            sink(gap_event)
        day = local_day()
        if day != last_day:
            last_day = day
        if stop_file.exists():
            stop_reason = "stop_file"
            break
        if deadline is not None and now_mono >= deadline:
            stop_reason = "duration"
            break
        try:
            sample = read_sample(ff_db, sh_db, day)
            for event in state.observe(now_mono, now_iso, sample):
                sink(event)
                if event["event"] == "baseline" and not baseline_written:
                    write_json_atomic(out_dir / "baseline.json", event["baseline"])
                    baseline_written = True
            if state.consecutive_errors == 0:
                state.last_error = state.last_error if state.read_errors == 0 else ""
        except Exception as exc:
            for event in state.observe_error(now_mono, now_iso, f"{type(exc).__name__}: {exc}"):
                sink(event)
        if now_mono - last_status >= args.status_every_sec:
            try:
                write_json_atomic(out_dir / "status.json", state.status_payload("running", now_mono, now_iso, started_mono, started_at))
            except Exception as exc:
                print(f"[HANZI-CROSSCHECK] 写 status.json 失败：{exc}", file=sys.stderr, flush=True)
            last_status = now_mono
        if now_mono - last_heartbeat >= args.heartbeat_sec:
            b = state.baseline
            cur = state.latest
            if b is not None and cur is not None:
                print(
                    f"[HANZI-CROSSCHECK] {now_iso} status={state.status_code()} FF={cur.ff_total} SH_cjk={cur.sh_cjk} SH_total={cur.sh_total} gap={cur.gap} baseline_gap={b.gap} drift={state.drift():+d} samples={state.samples}",
                    flush=True,
                )
            last_heartbeat = now_mono
        time.sleep(poll_sec)

    ended_mono = time.monotonic()
    ended_at = iso_now()
    sink({"ts": ended_at, "event": "stop", "reason": stop_reason, "duration_sec": round(ended_mono - started_mono, 1)})
    status = state.status_payload("stopped", ended_mono, ended_at, started_mono, started_at)
    status["stop_reason"] = stop_reason
    write_json_atomic(out_dir / "status.json", status)
    summary = state.summary_payload(stop_reason, started_at, ended_at, ended_mono - started_mono, poll_ms, settle_ms)
    summary["long_gaps"] = long_gaps
    write_json_atomic(out_dir / "summary.json", summary)
    (out_dir / "report.md").write_text(render_report(summary, str(out_dir)), encoding="utf-8")
    print(f"[HANZI-CROSSCHECK] 已结束：{stop_reason} verdict={summary['verdict']} changes={summary['changes']} baseline_gap={summary['baseline_gap']} final_gap={summary['final_gap']} drift={summary['final_gap_drift']:+d} report={out_dir / 'report.md'}", flush=True)
    return 0


def make_fixture(root: Path) -> tuple[Path, Path]:
    ff = root / "focusflow_hanzi.db"
    sh = root / "stats.db"
    with writable(ff) as c:
        c.execute("CREATE TABLE hanzi_counts(day TEXT NOT NULL, hour INTEGER NOT NULL, app TEXT NOT NULL, count INTEGER NOT NULL CHECK(count > 0), PRIMARY KEY(day,hour,app)) WITHOUT ROWID")
        c.executemany("INSERT INTO hanzi_counts VALUES(?,?,?,?)", [("2026-12-27", 0, "A.exe", 45), ("2026-12-27", 0, "B.exe", 3), ("2026-12-27", 1, "B.exe", 6), ("2026-12-27", 2, "A.exe", 37)])
    with writable(sh) as c:
        c.execute("CREATE TABLE stats_daily(day_key INTEGER PRIMARY KEY, cjk INTEGER NOT NULL DEFAULT 0, latin INTEGER NOT NULL DEFAULT 0, digit INTEGER NOT NULL DEFAULT 0, punct INTEGER NOT NULL DEFAULT 0, other INTEGER NOT NULL DEFAULT 0, active_ms INTEGER NOT NULL DEFAULT 0, first_word_hits INTEGER NOT NULL DEFAULT 0, first_word_total INTEGER NOT NULL DEFAULT 0)")
        c.execute("INSERT INTO stats_daily(day_key,cjk,latin,digit,punct,other) VALUES(20261227,81,9,56,3,0)")
    return ff, sh


def _update_fixture(ff: Path, sh: Path, ff_add: int = 0, cjk_add: int = 0, digit_add: int = 0, new_day: bool = False) -> None:
    with writable(ff) as c:
        if new_day:
            c.execute("INSERT INTO hanzi_counts VALUES(?,?,?,?)", ("2026-12-28", 0, "A.exe", max(ff_add, 1)))
        elif ff_add:
            c.execute("UPDATE hanzi_counts SET count=count+? WHERE day=? AND hour=? AND app=?", (ff_add, "2026-12-27", 2, "A.exe"))
    with writable(sh) as c:
        if new_day:
            c.execute("INSERT INTO stats_daily(day_key,cjk,latin,digit,punct,other) VALUES(20261228,?,0,0,0,0)", (max(cjk_add, 1),))
        else:
            c.execute("UPDATE stats_daily SET cjk=cjk+?, digit=digit+? WHERE day_key=20261227", (cjk_add, digit_add))


def self_test() -> int:
    checks = 0

    def check(cond: bool, message: str) -> None:
        nonlocal checks
        if not cond:
            raise AssertionError(message)
        checks += 1

    with tempfile.TemporaryDirectory(prefix="ff_crosscheck_") as td:
        root = Path(td)
        ff, sh = make_fixture(root)
        s = read_sample(ff, sh, "2026-12-27")
        check((s.ff_total, s.sh_cjk, s.sh_total, s.gap) == (91, 81, 149, 10), "初始样本读数")
        state = Crosscheck(5.0, "selftest")
        ev = state.observe(0.0, "t0", s)
        check(len(ev) == 1 and ev[0]["event"] == "baseline", "首样本只建基线")
        check(state.baseline is not None and state.baseline.gap == 10, "基线差值不被当成漂移")
        _update_fixture(ff, sh, ff_add=10, cjk_add=10, digit_add=21)
        s = read_sample(ff, sh, "2026-12-27")
        ev = state.observe(1.0, "t1", s)
        ch = [e for e in ev if e["event"] == "change"][0]
        check((ch["d_ff"], ch["d_sh_cjk"], ch["d_sh_non_cjk"], ch["gap_drift"]) == (10, 10, 21, 0), "两边汉字同步增长、数字不参与告警")
        check(state.status_code() == "ok", "同步后状态正常")
        _update_fixture(ff, sh, ff_add=7)
        s2 = read_sample(ff, sh, "2026-12-27")
        ev = state.observe(2.0, "t2", s2)
        check(any(e["event"] == "gap_pending" for e in ev), "仅 FocusFlow 增长先记为短暂差值")
        check(state.persistent_alerts == 0 and state.status_code() == "gap_pending", "未到复核窗口不告警")
        ev = state.observe(7.0, "t2b", s2)
        check(sum(1 for e in ev if e.get("kind") == "gap_persisted") == 1 and state.persistent_alerts == 1, "超过复核窗口产生一次持续告警")
        ev = state.observe(8.0, "t2c", s2)
        check(ev == [] and state.persistent_alerts == 1, "已告警后不重复刷告警")
        _update_fixture(ff, sh, cjk_add=7)
        s3 = read_sample(ff, sh, "2026-12-27")
        ev = state.observe(12.0, "t3", s3)
        rec = [e for e in ev if e["event"] == "gap_recovered"]
        check(len(rec) == 1 and rec[0]["had_persistent"] is True and state.drift() == 0, "水杉补上后差值恢复")
        check(state.status_code() == "ok", "恢复后状态回到 ok")
        before = read_sample(ff, sh, "2026-12-27")
        _update_fixture(ff, sh, digit_add=100)
        s4 = read_sample(ff, sh, "2026-12-27")
        ev = state.observe(13.0, "t4", s4)
        check(all(e["event"] == "change" for e in ev) and state.drift() == 0 and state.pending is None, "只有非汉字增加不触发任何差值事件")
        _update_fixture(ff, sh, new_day=True, cjk_add=5)
        s5 = read_sample(ff, sh, "2026-12-28")
        ev = state.observe(14.0, "t5", s5)
        check([e["event"] for e in ev] == ["day_rollover", "baseline"], "跨日重置基线")
        check(state.baseline is not None and state.baseline.day == "2026-12-28" and state.drift() == 0, "新一天基线与差值独立")
        with writable(ff) as c:
            c.execute("DELETE FROM hanzi_counts WHERE day=?", ("2026-12-28",))
        s6 = read_sample(ff, sh, "2026-12-28")
        ev = state.observe(15.0, "t6", s6)
        check(any(e["event"] == "alert" and e.get("kind") == "source_decreased" for e in ev), "同一天计数减少告警")
        check(state.decreased_alerts == 1 and state.baseline.ff_total == 0, "减少后重建基线")
        try:
            read_sample(root / "missing.db", sh, "2026-12-27")
            check(False, "缺失数据库应抛错")
        except FileNotFoundError:
            check(True, "缺失数据库报错")
        summ = state.summary_payload("self_test", "t0", "t6", 15.0, 1000, 5000)
        report = render_report(summ, str(root))
        check("短期" not in report and "短暂差值次数" in report and "水杉汉字分类 cjk" in report, "报告生成")
        with writable(ff) as c:
            c.execute("SELECT COUNT(*) FROM hanzi_counts")
        check(ff.is_file() and sh.is_file(), "仅操作临时夹具")
    print(f"HANZI_CROSSCHECK_SELF_TEST_OK checks={checks}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="FocusFlow 与 水杉输入法 今日汉字计数的只读对照器")
    p.add_argument("--focusflow-db", help="focusflow_hanzi.db 路径")
    p.add_argument("--shuishan-db", help="水杉 stats.db 路径")
    p.add_argument("--out-dir", help="监测会话输出目录（logs/hanzi-crosscheck/<时间戳>）")
    p.add_argument("--label", default="汉字计数对照", help="本次监测标签")
    p.add_argument("--poll-ms", type=int, default=DEFAULT_POLL_MS, help="采样间隔毫秒（默认 1000，最小 100）")
    p.add_argument("--settle-ms", type=int, default=DEFAULT_SETTLE_MS, help="差值持续多久才告警（默认 5000）")
    p.add_argument("--duration-min", type=float, default=DEFAULT_DURATION_MIN, help="最长监测分钟数（默认 480；0=不限直到写入 stop.flag）")
    p.add_argument("--status-every-sec", type=float, default=DEFAULT_STATUS_EVERY_SEC, help="status.json 刷新秒数（默认 2）")
    p.add_argument("--heartbeat-sec", type=float, default=DEFAULT_HEARTBEAT_SEC, help="控制台心跳秒数（默认 30）")
    p.add_argument("--stop-file", default=None, help="停止标记路径（默认 <out-dir>/stop.flag）")
    p.add_argument("--once", action="store_true", help="只读一次并打印 JSON，不落盘、不启动监测")
    p.add_argument("--self-test", action="store_true", help="只跑临时夹具自检，不碰生产库")
    return p


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        if hasattr(stream, "reconfigure"):
            try:
                stream.reconfigure(encoding="utf-8", errors="replace")
            except Exception:
                pass
    args = build_parser().parse_args()
    if args.self_test:
        return self_test()
    if args.once:
        return cmd_once(args)
    return run_monitor(args)


if __name__ == "__main__":
    sys.exit(main())
