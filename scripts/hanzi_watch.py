#!/usr/bin/env python3
"""FocusFlow 汉字统计日常观察器（只读、低开销、仅标准库）。

用途：在真实日常使用中持续观察 focusflow_hanzi.db 的计数增量、FocusFlow 进程/可执行文件
状态、前台应用进程名与系统空闲时长，把事件写成 JSONL，并产出可读的 Markdown 报告。
它不读取、打印或保存任何文本内容、窗口标题、按键序列或剪贴板内容。

用法示例（在仓库根目录，使用任意 Python 3.10+）：
  python scripts/hanzi_watch.py --once --db <focusflow_hanzi.db> --exe <FocusFlow.exe>
  python scripts/hanzi_watch.py --label 日常观察 --db <focusflow_hanzi.db> --exe <FocusFlow.exe> \
      --duration-min 480 --poll-ms 1000 --stop-on-alert
  python scripts/hanzi_watch.py --mark "开始：在 Obsidian 正常打字" --session-dir <输出目录>
  python scripts/hanzi_watch.py --repair-session <输出目录>
  python scripts/hanzi_watch.py --self-test

停止方式：在输出目录放一个 stop.flag（默认即监听 <输出目录>/stop.flag；可用 --stop-file 改路径），
观察器会在 0.2 秒内察觉并收尾；出现严重告警且带 --stop-on-alert 也会自动收尾。

输出目录内：
  events.jsonl  全部事件（start/baseline/delta/burst/alert/mark/process/foreground/integrity/stop…）
  status.json   每 2 秒刷新的实时状态，可随时读取给用户看进度
  baseline.json 开始时的全表计数快照与完整性检查
  summary.json  结束时的机器可读汇总
  report.md     结束时生成的中文报告（含按应用/时段汇总、最大连续输入、告警与标记区间）
  marks.jsonl   场景标记（由 --mark 追加，观察器按时间读入）

安全说明：数据库只以 mode=ro + PRAGMA query_only 打开；本脚本对 FocusFlow 不做任何写操作。
"""
from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from collections import defaultdict, deque
from contextlib import closing
from datetime import datetime
from pathlib import Path
from typing import Any

IS_WINDOWS = os.name == "nt"
SCRIPT_REPO = Path(__file__).resolve().parent.parent
DB_FILE = "focusflow_hanzi.db"
DEFAULT_POLL_MS = 1000
DEFAULT_LARGE_DELTA = 80
DEFAULT_BURST_WINDOW_SEC = 10.0
DEFAULT_BURST_LIMIT = 180
DEFAULT_IDLE_ALERT_MS = 3500
DEFAULT_HASH_EVERY_SEC = 30.0
DEFAULT_INTEGRITY_EVERY_SEC = 300.0
DEFAULT_STATUS_EVERY_SEC = 2.0
DEFAULT_BURST_GAP_SEC = 3.0
WIN_ERROR_NO_MORE_FILES = 18


def _toolhelp_next_is_end(win_error: int) -> bool:
    """Toolhelp 遍历结束的唯一合法判据：ERROR_NO_MORE_FILES（Win32 18）。

    其它错误表示枚举被中途截断；必须返回 None 让上层保留上一份完整快照，
    不能返回半张表——那会让 FocusFlow 进程凭空消失、前台应用变成 pid:N。
    """
    return win_error == WIN_ERROR_NO_MORE_FILES


# ---------------------------------------------------------------------------
# 时间 / JSON 小工具
# ---------------------------------------------------------------------------
def _local_now() -> datetime:
    return datetime.now().astimezone()


def iso_now() -> str:
    return _local_now().isoformat(timespec="seconds")


def iso_from_epoch(epoch: float) -> str:
    return datetime.fromtimestamp(epoch).astimezone().isoformat(timespec="seconds")


def write_json_atomic(path: Path, obj: Any) -> None:
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, path)


def file_sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _split_record_lines(text: str) -> list[str]:
    """按 JSONL 记录换行（LF / CRLF / CR）切行，不用 str.splitlines()。

    str.splitlines() 还会在 U+2028/U+2029/U+0085 等 Unicode 行分隔符上切开；
    json.dumps(ensure_ascii=False) 并不转义它们，标记文本里只要带一个 U+2028，
    一条合法记录就会被切成两段坏 JSON，整条标记丢失。
    """
    normalized = text.replace("\r\n", "\n").replace("\r", "\n")
    lines = normalized.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    return lines


# ---------------------------------------------------------------------------
# Win32 只读探针（ctypes）：进程名 / 前台进程 / 空闲时长
# ---------------------------------------------------------------------------
if IS_WINDOWS:
    from ctypes import wintypes

    _k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    _u32 = ctypes.WinDLL("user32", use_last_error=True)

    class _PROCESSENTRY32W(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", wintypes.LONG),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    class _LASTINPUTINFO(ctypes.Structure):
        _fields_ = [("cbSize", wintypes.UINT), ("dwTime", wintypes.DWORD)]

    _k32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    _k32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    _k32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_PROCESSENTRY32W)]
    _k32.Process32FirstW.restype = wintypes.BOOL
    _k32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(_PROCESSENTRY32W)]
    _k32.Process32NextW.restype = wintypes.BOOL
    _k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    _k32.OpenProcess.restype = wintypes.HANDLE
    _k32.CloseHandle.argtypes = [wintypes.HANDLE]
    _k32.CloseHandle.restype = wintypes.BOOL
    _k32.QueryFullProcessImageNameW.argtypes = [
        wintypes.HANDLE,
        wintypes.DWORD,
        wintypes.LPWSTR,
        ctypes.POINTER(wintypes.DWORD),
    ]
    _k32.QueryFullProcessImageNameW.restype = wintypes.BOOL
    _k32.GetTickCount64.argtypes = []
    _k32.GetTickCount64.restype = ctypes.c_ulonglong
    _u32.GetForegroundWindow.argtypes = []
    _u32.GetForegroundWindow.restype = wintypes.HWND
    _u32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    _u32.GetWindowThreadProcessId.restype = wintypes.DWORD
    _u32.GetLastInputInfo.argtypes = [ctypes.POINTER(_LASTINPUTINFO)]
    _u32.GetLastInputInfo.restype = wintypes.BOOL

    _INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value
    _TH32CS_SNAPPROCESS = 0x00000002
    _PROCESS_QUERY_LIMITED_INFORMATION = 0x1000

    def list_processes() -> dict[int, str] | None:
        """pid -> exe 文件名；枚举失败返回 None（区别于系统里真的没有进程）。"""
        snap = _k32.CreateToolhelp32Snapshot(_TH32CS_SNAPPROCESS, 0)
        if not snap or snap == _INVALID_HANDLE_VALUE:
            return None
        try:
            entry = _PROCESSENTRY32W()
            entry.dwSize = ctypes.sizeof(_PROCESSENTRY32W)
            if not _k32.Process32FirstW(snap, ctypes.byref(entry)):
                return None
            out: dict[int, str] = {}
            while True:
                out[int(entry.th32ProcessID)] = entry.szExeFile
                ctypes.set_last_error(0)
                if not _k32.Process32NextW(snap, ctypes.byref(entry)):
                    if not _toolhelp_next_is_end(ctypes.get_last_error()):
                        return None
                    break
            return out
        finally:
            _k32.CloseHandle(snap)

    def process_image_path(pid: int) -> str | None:
        h = _k32.OpenProcess(_PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not h:
            return None
        try:
            buf = ctypes.create_unicode_buffer(32768)
            size = wintypes.DWORD(len(buf))
            if _k32.QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(size)):
                return buf.value
            return None
        finally:
            _k32.CloseHandle(h)

    def foreground_pid() -> int:
        hwnd = _u32.GetForegroundWindow()
        if not hwnd:
            return 0
        pid = wintypes.DWORD(0)
        _u32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        return int(pid.value)

    def idle_ms() -> int | None:
        info = _LASTINPUTINFO()
        info.cbSize = ctypes.sizeof(_LASTINPUTINFO)
        if not _u32.GetLastInputInfo(ctypes.byref(info)):
            return None
        now32 = int(_k32.GetTickCount64()) & 0xFFFFFFFF
        return (now32 - int(info.dwTime)) & 0xFFFFFFFF
else:  # 仅便于在非 Windows 上跑 --self-test；真实观察只针对 Windows 桌面

    def list_processes() -> dict[int, str] | None:
        return {}

    def process_image_path(pid: int) -> str | None:
        return None

    def foreground_pid() -> int:
        return 0

    def idle_ms() -> int | None:
        return None


# ---------------------------------------------------------------------------
# 只读数据库与纯逻辑
# ---------------------------------------------------------------------------
class DBReader:
    """以只读 URI 打开 focusflow_hanzi.db，绝不创建或修改文件。"""

    def __init__(self, path: Path):
        self.path = Path(path).expanduser()

    def _connect(self) -> sqlite3.Connection:
        uri = self.path.resolve().as_uri() + "?mode=ro"
        conn = sqlite3.connect(uri, uri=True, timeout=2.0)
        conn.execute("PRAGMA query_only = ON")
        return conn

    def read_rows(self) -> dict[tuple[str, int, str], int]:
        if not self.path.is_file():
            raise FileNotFoundError(f"汉字统计库不存在：{self.path}")
        with closing(self._connect()) as conn:
            rows = conn.execute("SELECT day, hour, app, count FROM hanzi_counts").fetchall()
        out: dict[tuple[str, int, str], int] = {}
        for day, hour, app, count in rows:
            key = (str(day), int(hour), str(app))
            out[key] = out.get(key, 0) + int(count)
        return out

    def quick_check(self) -> str:
        with closing(self._connect()) as conn:
            rows = conn.execute("PRAGMA quick_check").fetchall()
        return "; ".join(str(r[0]) for r in rows) if rows else "(no result)"


def diff_rows(
    old: dict[tuple[str, int, str], int], new: dict[tuple[str, int, str], int]
) -> tuple[list[tuple[tuple[str, int, str], int, int, int]], list[tuple[tuple[str, int, str], int, int]], list[tuple[tuple[str, int, str], int]]]:
    """比较相邻两次全表快照。

    返回 (increases, decreases, removed)：
      increases: (key, old_count, new_count, positive_delta) —— 新出现的行按旧值 0 计；
      decreases: (key, old_count, new_count) —— 行还在但计数变小；
      removed:   (key, old_count) —— 行消失（重置 / 清理 / 换库）。
    不会把减少或消失误当成新键入。
    """
    increases: list[tuple[tuple[str, int, str], int, int, int]] = []
    decreases: list[tuple[tuple[str, int, str], int, int]] = []
    removed: list[tuple[tuple[str, int, str], int]] = []
    for key in sorted(new):
        new_v = new[key]
        old_v = old.get(key)
        if old_v is None:
            if new_v > 0:
                increases.append((key, 0, new_v, new_v))
        elif new_v > old_v:
            increases.append((key, old_v, new_v, new_v - old_v))
        elif new_v < old_v:
            decreases.append((key, old_v, new_v))
    for key in sorted(old):
        if key not in new:
            removed.append((key, old[key]))
    return increases, decreases, removed


def summarize_rows(rows: dict[tuple[str, int, str], int], today_key: str) -> dict[str, Any]:
    by_app: dict[str, int] = defaultdict(int)
    by_day: dict[str, int] = defaultdict(int)
    by_hour: dict[int, int] = defaultdict(int)
    for (day, hour, app), count in rows.items():
        by_app[app] += count
        by_day[day] += count
        by_hour[hour] += count
    return {
        "rows": len(rows),
        "total": sum(rows.values()),
        "today_day": today_key,
        "today": sum(v for (d, _h, _a), v in rows.items() if d == today_key),
        "by_app": dict(sorted(by_app.items(), key=lambda kv: (-kv[1], kv[0]))),
        "by_day": dict(sorted(by_day.items())),
        "by_hour": {str(k): by_hour[k] for k in sorted(by_hour)},
    }


class BurstTracker:
    """把相邻、同应用同时段、间隔不超过 gap 秒的增量合并成一次连续输入段。"""

    def __init__(self, gap_sec: float = DEFAULT_BURST_GAP_SEC):
        self.gap = float(gap_sec)
        self.bursts: list[dict[str, Any]] = []
        self._cur: dict[str, Any] | None = None

    def add(
        self,
        ts: float,
        key: tuple[str, int, str],
        delta: int,
        fg: str,
        fg_match: bool,
        idle: int | None,
    ) -> dict[str, Any]:
        b = self._cur
        if b is not None and b["_key"] == key and 0.0 <= ts - b["end_ts"] <= self.gap:
            b["total"] += delta
            b["events"] += 1
            b["end_ts"] = ts
            b["max_single_delta"] = max(b["max_single_delta"], delta)
            if idle is not None:
                b["max_idle_ms"] = max(b["max_idle_ms"], idle)
            if fg_match:
                b["fg_matches"] += 1
            else:
                b["fg_mismatch"] += 1
            if fg not in b["_fgs"]:
                b["_fgs"].append(fg)
        else:
            day, hour, app = key
            b = {
                "_key": key,
                "_fgs": [fg],
                "day": day,
                "hour": hour,
                "app": app,
                "start_ts": ts,
                "end_ts": ts,
                "total": delta,
                "events": 1,
                "max_single_delta": delta,
                "max_idle_ms": idle if idle is not None else 0,
                "fg_matches": 1 if fg_match else 0,
                "fg_mismatch": 0 if fg_match else 1,
            }
            self.bursts.append(b)
            self._cur = b
        return b

    @staticmethod
    def public(b: dict[str, Any]) -> dict[str, Any]:
        return {
            "day": b["day"],
            "hour": b["hour"],
            "app": b["app"],
            "start": iso_from_epoch(b["start_ts"]),
            "end": iso_from_epoch(b["end_ts"]),
            "duration_sec": round(max(0.0, b["end_ts"] - b["start_ts"]), 2),
            "total": b["total"],
            "events": b["events"],
            "max_single_delta": b["max_single_delta"],
            "max_idle_ms": b["max_idle_ms"],
            "fg_matches": b["fg_matches"],
            "fg_mismatch": b["fg_mismatch"],
            "foregrounds": list(b["_fgs"]),
        }


# ---------------------------------------------------------------------------
# 观察器
# ---------------------------------------------------------------------------
class Monitor:
    def __init__(self, args: argparse.Namespace, db: DBReader, out_dir: Path, exe: Path | None):
        self.args = args
        self.db = db
        self.out_dir = Path(out_dir)
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.events_path = self.out_dir / "events.jsonl"
        if self.events_path.exists():
            raise FileExistsError(f"输出目录已有 events.jsonl，请换一个新目录：{self.events_path}")
        self.events_file = open(self.events_path, "x", encoding="utf-8")
        self.marks_path = self.out_dir / "marks.jsonl"
        self.exe = Path(exe).expanduser().resolve() if exe else None
        self.exe_name = self.exe.name.lower() if self.exe else "focusflow.exe"
        self.poll_sec = max(0.05, args.poll_ms / 1000.0)
        self.duration_sec = None if args.duration_min <= 0 else float(args.duration_min) * 60.0
        # 默认就监听会话目录里的 stop.flag：操作者只需写这个文件，不必记得启动时传 --stop-file。
        self.stop_file = Path(args.stop_file) if args.stop_file else (self.out_dir / "stop.flag")
        self.burst_gap_sec = float(args.burst_gap_sec)
        self.large_delta = int(args.large_delta)
        self.burst_window_sec = float(args.burst_window_sec)
        self.burst_limit = int(args.burst_limit)
        self.idle_alert_ms = int(args.idle_alert_ms)
        self.hash_every_sec = float(args.hash_every_sec)
        self.integrity_every_sec = float(args.integrity_every_sec)
        self.status_every_sec = float(args.status_every_sec)
        self.stop_on_alert = bool(args.stop_on_alert)

        self.started_epoch = time.time()
        self.started_iso = iso_from_epoch(self.started_epoch)
        self.started_mono = time.monotonic()
        self.deadline_mono = None if self.duration_sec is None else self.started_mono + self.duration_sec
        self.label = args.label or ""
        self.stop_reason: str | None = None
        self.should_stop = False
        self._finished = False
        self._finalizing = False
        self.process_enum_ok: bool | None = None
        self.process_enum_failures = 0

        self.baseline_rows: dict[tuple[str, int, str], int] | None = None
        self.baseline_summary: dict[str, Any] | None = None
        self.last_rows: dict[tuple[str, int, str], int] | None = None
        self.last_read_mono: float | None = None
        self.last_read_epoch: float | None = None
        self.last_status_mono: float | None = None
        self.last_integrity_mono: float | None = None
        self.last_hash_mono: float | None = None
        self.exe_hash_start: str | None = None
        self.exe_hash_current: str | None = None
        self.exe_hash_ok: bool | None = None
        self._hash_alerted: set[str] = set()
        self.last_integrity_result: str | None = None

        self.db_consecutive_errors = 0
        self.db_critical = False
        self.db_first_error_epoch: float | None = None
        self.db_last_error: str | None = None
        self.db_error_count = 0
        self._error_logged_for_outage = False

        self.pids_prev: list[int] | None = None
        self.pids: list[int] = []
        self.paths: dict[str, str | None] = {}
        self.ever_had_process = False
        self.process_count = 0
        self._proc_events_initialized = False
        self._last_path_check_mono = 0.0
        self._once: set[str] = set()

        self.fg_app: str | None = None
        self.fg_since_mono: float | None = None
        self.fg_durations: dict[str, float] = defaultdict(float)
        self.fg_changes = 0
        self.idle_ms: int | None = None
        self.last_procs: dict[int, str] | None = None

        self.delta_events = 0
        self.observed_increment = 0
        self.observed_removed_total = 0
        self.max_single_delta = 0
        self.delta_by_app: dict[str, int] = defaultdict(int)
        self.delta_by_target: dict[tuple[str, int, str], int] = defaultdict(int)
        self.delta_by_session_app: dict[str, int] = defaultdict(int)
        self.delta_log: list[tuple[float, tuple[str, int, str], int]] = []
        self.delayed_polls = 0
        self.delayed_increment = 0
        self.alerts: list[dict[str, Any]] = []
        self.alert_seq = 0
        self.bursts = BurstTracker(self.burst_gap_sec)
        self.rolling: deque[tuple[float, int]] = deque()
        self._last_rate_alert_mono = -1e18
        self.marks: list[dict[str, Any]] = []
        self._marks_seen = 0
        self._marks_error_logged = False
        self.foreground_events = 0

    # ----- 事件与状态 -----
    def emit(self, kind: str, **fields: Any) -> dict[str, Any]:
        ev = {"ts": round(time.time(), 3), "iso": iso_now(), "kind": kind}
        ev.update(fields)
        self.events_file.write(json.dumps(ev, ensure_ascii=False, separators=(",", ":")) + "\n")
        self.events_file.flush()
        return ev

    def alert(self, kind: str, severity: str, message: str, details: dict[str, Any] | None = None, once_key: str | None = None) -> bool:
        """记录一条告警；同一 once_key 只记一次（用于持续状态类告警）。返回是否真的记录了。"""
        if once_key is not None:
            if once_key in self._once:
                return False
            self._once.add(once_key)
        self.alert_seq += 1
        rec = {
            "id": self.alert_seq,
            "ts": round(time.time(), 3),
            "iso": iso_now(),
            "kind": kind,
            "severity": severity,
            "message": message,
            "details": details or {},
        }
        self.alerts.append(rec)
        self.emit("alert", alert_kind=kind, severity=severity, message=message, alert_id=self.alert_seq, details=details or {})
        print(f"[HANZI-WATCH][ALERT][{severity}] {message}", flush=True)
        if severity == "critical" and self.stop_on_alert and not self._finalizing:
            self.should_stop = True
            if self.stop_reason is None:
                self.stop_reason = f"critical_alert:{kind}"
        self.maybe_write_status(force=True)
        return True

    def _now_today(self) -> str:
        return _local_now().strftime("%Y-%m-%d")

    def status_payload(self, state: str = "running") -> dict[str, Any]:
        rows = self.last_rows if self.last_rows is not None else (self.baseline_rows or {})
        today = self._now_today()
        summary = summarize_rows(rows, today)
        baseline_total = sum(self.baseline_rows.values()) if self.baseline_rows is not None else None
        crit = sum(1 for a in self.alerts if a["severity"] == "critical")
        warn = sum(1 for a in self.alerts if a["severity"] == "warning")
        bursts_public = [BurstTracker.public(b) for b in self.bursts.bursts[-5:]]
        return {
            "session": self.out_dir.name,
            "label": self.label,
            "state": state,
            "stop_reason": self.stop_reason,
            "started_at": self.started_iso,
            "updated_at": iso_now(),
            "elapsed_sec": round(time.monotonic() - self.started_mono, 1),
            "db": {
                "path": str(self.db.path),
                # 最近一次读取是否成功：出错时 last_rows 仍保留上次成功快照，
                # 只看 is not None 会把连续失败中的状态报成 read_ok=true。
                "read_ok": self.last_rows is not None and self.db_consecutive_errors == 0,
                "last_read_at": iso_from_epoch(self.last_read_epoch) if self.last_read_epoch else None,
                "rows": summary["rows"],
                "total": summary["total"],
                "baseline_total": baseline_total,
                "today_day": today,
                "today": summary["today"],
                "baseline_today": self.baseline_summary["today"] if self.baseline_summary else None,
                "observed_increment": self.observed_increment,
                "observed_removed": self.observed_removed_total,
                "integrity_last": self.last_integrity_result,
                "consecutive_errors": self.db_consecutive_errors,
            },
            "process": {
                "watched_exe": str(self.exe) if self.exe else None,
                "pids": list(self.pids),
                "paths": dict(self.paths),
                "exe_sha256": self.exe_hash_current,
                "exe_sha256_at_start": self.exe_hash_start,
                "exe_hash_ok": self.exe_hash_ok,
                "event_count": self.process_count,
                "enumeration_ok": self.process_enum_ok,
            },
            "foreground": {
                "app": self.fg_app,
                "since": iso_from_epoch(
                    time.time() - (time.monotonic() - self.fg_since_mono)
                ) if self.fg_app and self.fg_since_mono is not None else (iso_now() if self.fg_app else None),
            },
            "idle_ms": self.idle_ms,
            "delta_events": self.delta_events,
            "observed_increment": self.observed_increment,
            "delta_by_app": dict(sorted(self.delta_by_app.items(), key=lambda kv: (-kv[1], kv[0]))),
            "delta_by_target": [
                {"day": d, "hour": h, "app": a, "count": c}
                for (d, h, a), c in sorted(self.delta_by_target.items(), key=lambda kv: (-kv[1], kv[0]))
            ],
            "recent_bursts": bursts_public,
            "alert_counts": {"critical": crit, "warning": warn, "total": len(self.alerts)},
            "recent_alerts": self.alerts[-8:],
            "delayed_polls": self.delayed_polls,
            "delayed_increment": self.delayed_increment,
            "marks": self.marks[-20:],
            "out_dir": str(self.out_dir),
        }

    def maybe_write_status(self, force: bool = False) -> None:
        mono = time.monotonic()
        if not force and self.last_status_mono is not None and mono - self.last_status_mono < self.status_every_sec:
            return
        self.last_status_mono = mono
        try:
            write_json_atomic(self.out_dir / "status.json", self.status_payload("running"))
        except Exception as exc:  # 状态文件写失败不能打断观察
            print(f"[HANZI-WATCH][WARN] 写 status.json 失败：{exc}", flush=True)

    # ----- 进程 / 可执行文件 -----
    def _verify_paths(self, mono: float, force: bool = False) -> None:
        if not self.pids:
            self.paths = {}
            return
        if not force and mono - self._last_path_check_mono < self.hash_every_sec:
            return
        self._last_path_check_mono = mono
        self.paths = {str(pid): process_image_path(pid) for pid in self.pids}
        if self.exe is not None:
            expected = os.path.normcase(str(self.exe))
            for pid in self.pids:
                actual = self.paths.get(str(pid))
                if actual is None:
                    self.emit("process_path_unreadable", pid=pid)
                elif os.path.normcase(str(Path(actual).resolve())) != expected:
                    self.alert(
                        "process_path_mismatch",
                        "warning",
                        f"FocusFlow 进程路径与预期不一致：pid={pid} 实际={actual} 预期={self.exe}",
                        {"pid": pid, "actual": actual, "expected": str(self.exe)},
                        once_key="process_path:" + str(pid),
                    )

    def check_exe_hash(self, force: bool = False) -> None:
        if self.exe is None:
            return
        mono = time.monotonic()
        if not force and self.last_hash_mono is not None and mono - self.last_hash_mono < self.hash_every_sec:
            return
        self.last_hash_mono = mono
        try:
            digest = file_sha256(self.exe)
        except OSError as exc:
            # 读不到时 exe_hash_current 还是上次的旧摘要，不能让它看起来像当前实测；
            # status.process.exe_hash_ok 明确给 false，恢复成功后再回 true。
            self.exe_hash_ok = False
            self.alert("exe_hash_unreadable", "warning", f"无法读取 FocusFlow.exe 计算哈希：{exc}", once_key="exe_hash_unreadable")
            return
        # 恢复读取后把「本轮已告警过读不到」清掉：下一次再读不到是新的故障。
        self.exe_hash_ok = True
        self._once.discard("exe_hash_unreadable")
        if self.exe_hash_start is None:
            self.exe_hash_start = digest
            self.exe_hash_current = digest
            self.emit("exe_hash", phase="start", path=str(self.exe), sha256=digest)
            return
        self.exe_hash_current = digest
        if digest == self.exe_hash_start:
            # 文件被换回原始版本（更新失败回滚/还原）：清掉去重集合，之后再被换成
            # 之前出现过的那一版仍是新的一次变更，必须再次告警。
            self._hash_alerted.clear()
        elif digest not in self._hash_alerted:
            # 只抑制「同一份非原始哈希连续复查」的重复告警；换到另一份后又换回来
            # 是一次新的变更，同样要报。
            self._hash_alerted.clear()
            self._hash_alerted.add(digest)
            self.alert(
                "exe_hash_changed",
                "critical",
                f"监测期间 {self.exe.name} 被替换/更新：SHA-256 {self.exe_hash_start[:12]}… → {digest[:12]}…",
                {"before": self.exe_hash_start, "after": digest},
            )
            self.emit("exe_hash", phase="changed", path=str(self.exe), sha256=digest)

    def _track_process_enum(self, procs: dict[int, str] | None) -> bool:
        """统一记录进程枚举健康度（有/无 --exe 两条观察分支都必须走这里）。

        原先 poll_processes 的失败告警只覆盖指定 --exe 的分支；没给 --exe 时
        observe() 直接 list_processes() 并只在成功时更新 last_procs，失败完全静默，
        status.process.enumeration_ok 一直是 null。"""
        if procs is None:
            if self.process_enum_ok is not False:
                self.process_enum_ok = False
                self.process_enum_failures += 1
                self.emit("process_enum_failed")
                self.alert(
                    "process_enum_failed",
                    "warning",
                    "进程枚举失败：无法确认 FocusFlow 进程与前台应用（沿用上一份成功快照，若有）",
                )
            return False
        if self.process_enum_ok is False:
            self.emit("process_enum_recovered")
        self.process_enum_ok = True
        return True

    def poll_processes(self, mono: float) -> None:
        procs = list_processes()
        if not self._track_process_enum(procs):
            self._proc_events_initialized = True
            return
        assert procs is not None
        # 枚举偶发失败时保留上一份成功快照：update_foreground 要靠它把 pid 翻成应用名，
        # 清成 None 会让同一枚前台 pid 这拍叫 pid:222、下拍又叫 probe.exe，白记一次切换。
        self.last_procs = procs
        self._proc_events_initialized = True
        pids = sorted(pid for pid, name in procs.items() if name.lower() == self.exe_name)
        self.process_count += 1
        prev = self.pids_prev
        if prev is None:
            self.pids_prev = pids
            self.pids = pids
            self.emit("process", phase="initial", pids=pids)
            if pids:
                self.ever_had_process = True
                self._verify_paths(mono, force=True)
                self.check_exe_hash(force=True)
            elif self.exe is not None:
                self.alert("process_not_found", "critical", f"监测开始时没有找到 {self.exe_name} 进程", {"exe": str(self.exe)})
            return
        if pids != prev:
            old = list(prev)
            # 退出的 pid 不再可能对应原进程；清掉它的路径告警去重键，
            # 否则 Windows 复用同一 pid 的新进程再出现路径不符时会被永久去重吞掉。
            for old_pid in old:
                if old_pid not in pids:
                    self._once.discard("process_path:" + str(old_pid))
            self.pids_prev = pids
            self.pids = pids
            if pids and not old:
                if self.ever_had_process:
                    self.alert("process_restarted", "critical", f"FocusFlow 进程从无到有：pid {old} → {pids}", {"old_pids": old, "new_pids": pids})
                else:
                    self.emit("process", phase="appeared", pids=pids)
                    self.ever_had_process = True
                self._verify_paths(mono, force=True)
                self.check_exe_hash(force=True)
            elif not pids and old:
                self.paths = {}
                self.alert("process_down", "critical", f"监测期间 FocusFlow 进程消失（原 pid {old}）", {"old_pids": old})
            elif pids and old:
                self.paths = {}
                self.alert("process_restarted", "critical", f"FocusFlow 进程号变化：{old} → {pids}（应用可能重启/崩溃后重开）", {"old_pids": old, "new_pids": pids})
                self._verify_paths(mono, force=True)
                self.check_exe_hash(force=True)
        elif pids:
            self._verify_paths(mono)
            self.check_exe_hash()

    # ----- 前台 / 输入空闲 -----
    def update_foreground(self, mono: float) -> None:
        procs = self.last_procs
        pid = foreground_pid()
        if pid and procs is not None:
            fg = procs.get(pid, f"pid:{pid}")
        elif pid:
            fg = f"pid:{pid}"
        else:
            fg = "(none)"
        self.idle_ms = idle_ms()
        if self.fg_app is None:
            self.fg_app = fg
            self.fg_since_mono = mono
            self.emit("foreground", previous=None, current=fg, initial=True)
            return
        if fg != self.fg_app:
            if pid and self.fg_app == f"pid:{pid}":
                # 同一个进程只是从「pid:N」占位名补成了真实 exe 名（刚启动/上次枚举失败）：
                # 不是切换应用，保留起始时刻与累计时长，别把这段时间拆到假应用 pid:N 上。
                prev = self.fg_app
                self.fg_app = fg
                self.emit("foreground", previous=prev, current=fg, renamed=True)
                return
            if self.fg_since_mono is not None:
                self.fg_durations[self.fg_app] += max(0.0, mono - self.fg_since_mono)
            prev = self.fg_app
            self.fg_app = fg
            self.fg_since_mono = mono
            self.fg_changes += 1
            self.foreground_events += 1
            self.emit("foreground", previous=prev, current=fg)

    # ----- 标记 -----
    def process_marks(self) -> None:
        if not self.marks_path.exists():
            if self._marks_seen or self.marks:
                # 标记文件被整个删掉：旧内容不再代表当前文件，清掉已读快照，
                # 旧实现会留着已删标记，且 _marks_seen 过大导致重建的小文件被跳过。
                self._marks_seen = 0
                self.marks.clear()
            return
        try:
            # 写标记中途崩掉可能留下半个 UTF-8 多字节字符；严格解码会抛
            # UnicodeDecodeError（不是 OSError），直接把观察循环带走。这里用替换字符
            # 解码，坏行按 JSONDecodeError 跳过，后面的合法标记照样读。
            text = self.marks_path.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            if not self._marks_error_logged:
                self._marks_error_logged = True
                self.emit("mark_read_error", error=str(exc))
            return
        # 读成功即恢复：下一次再读不到是新的故障，要重新留一条 mark_read_error。
        self._marks_error_logged = False
        lines = _split_record_lines(text)
        ended_with_newline = text.endswith(("\n", "\r"))
        if len(lines) < self._marks_seen:  # 文件被截短：从头再读
            self._marks_seen = 0
            # 从头再读前必须清掉旧快照；只把游标归零会把仍在文件里的标记重新 append，
            # 报告时间线出现重复行（旧实现 2 行截成 1 行后会变成 3 条标记）。
            self.marks.clear()
        while self._marks_seen < len(lines):
            line = lines[self._marks_seen]
            if not line.strip():
                self._marks_seen += 1
                continue
            try:
                rec = json.loads(line)
            except json.JSONDecodeError:
                # 只有「最后一行且还没换行」才可能是正在写的半行，下一拍再读；
                # 已经换行的坏行若也 break，会永远卡在这里，后面的合法标记全读不到。
                if self._marks_seen == len(lines) - 1 and not ended_with_newline:
                    break
                bad_line = self._marks_seen + 1
                self._marks_seen += 1
                self.emit("mark_invalid", line=bad_line, error="JSONDecodeError")
                continue
            self._marks_seen += 1
            if not isinstance(rec, dict) or not isinstance(rec.get("mark"), str):
                continue
            ts = rec.get("ts")
            if not isinstance(ts, (int, float)) or isinstance(ts, bool):
                ts = time.time()
            try:
                ts_value = float(ts)
                if not (ts_value == ts_value and abs(ts_value) != float("inf")):
                    raise ValueError("non-finite timestamp")
                iso_text = rec.get("iso") or iso_from_epoch(ts_value)
            except (OSError, OverflowError, ValueError) as exc:
                # 手改/损坏的 ts 大到墙钟换算溢出（如 1e30）或非有限数：跳过这一条并留痕，
                # 不能让 process_marks 抛异常把整个观察循环带走。
                self.emit("mark_invalid", line=self._marks_seen, error=f"bad timestamp: {type(exc).__name__}")
                continue
            item = {"ts": ts_value, "iso": iso_text, "mark": rec["mark"]}
            self.marks.append(item)
            self.emit("mark", mark=item["mark"], marked_at=item["iso"], marked_epoch=item["ts"])
            self.maybe_write_status(force=True)

    # ----- 数据库读取与事件处理 -----
    def _handle_db_error(self, exc: Exception) -> None:
        mono = time.monotonic()
        self.db_consecutive_errors += 1
        self.db_error_count += 1
        self.db_last_error = f"{type(exc).__name__}: {exc}"
        if self.db_first_error_epoch is None:
            self.db_first_error_epoch = time.time()
        if not self._error_logged_for_outage:
            self._error_logged_for_outage = True
            self.emit("db_read_error", error=self.db_last_error, consecutive=self.db_consecutive_errors)
        if self.db_consecutive_errors >= 3 and not self.db_critical:
            self.db_critical = True
            self.alert(
                "db_read_error",
                "critical",
                f"连续 {self.db_consecutive_errors} 次读取汉字统计库失败：{self.db_last_error}",
                {"consecutive": self.db_consecutive_errors, "first_error_epoch": self.db_first_error_epoch, "error": self.db_last_error},
            )
        self.maybe_write_status()

    def _handle_db_success(self, rows: dict[tuple[str, int, str], int], epoch: float, mono: float) -> None:
        if self.db_consecutive_errors or self.db_critical:
            down_for = (epoch - self.db_first_error_epoch) if self.db_first_error_epoch else 0.0
            self.emit("db_recovered", missing_sec=round(down_for, 2), consecutive_errors=self.db_consecutive_errors)
            self.db_consecutive_errors = 0
            self.db_first_error_epoch = None
            self.db_critical = False
            self._error_logged_for_outage = False
            self._once.discard("db_read_error")

        if self.baseline_rows is None:
            self.baseline_rows = rows
            self.last_rows = rows
            self.last_read_mono = mono
            self.last_read_epoch = epoch
            today = self._now_today()
            self.baseline_summary = summarize_rows(rows, today)
            try:
                integrity = self.db.quick_check()
            except Exception as exc:  # noqa: BLE001
                integrity = f"error: {exc}"
            self.last_integrity_result = integrity
            self.last_integrity_mono = mono
            snap = {
                "captured_at": iso_from_epoch(epoch),
                "db_path": str(self.db.path),
                "summary": self.baseline_summary,
                "integrity": integrity,
                "rows": [
                    {"day": d, "hour": h, "app": a, "count": c}
                    for (d, h, a), c in sorted(rows.items())
                ],
            }
            write_json_atomic(self.out_dir / "baseline.json", snap)
            self.emit("baseline", **self.baseline_summary, integrity=integrity)
            self.emit("integrity", phase="start", result=integrity)
            if integrity != "ok":
                self.alert("integrity_failed", "critical", f"开始时的完整性与快速检查未通过：{integrity}", {"phase": "start", "result": integrity})
            self.check_exe_hash(force=True)
            self.maybe_write_status(force=True)
            return

        prev_rows = self.last_rows if self.last_rows is not None else {}
        increases, decreases, removed = diff_rows(prev_rows, rows)
        since_last = (mono - self.last_read_mono) if self.last_read_mono is not None else self.poll_sec
        delayed_threshold = max(3.0, self.poll_sec * 3.0)
        delayed = since_last > delayed_threshold
        self.last_read_mono = mono
        self.last_read_epoch = epoch
        self.last_rows = rows

        if delayed:
            self.delayed_polls += 1
            poll_total = sum(x[3] for x in increases)
            self.delayed_increment += poll_total
            self.emit("observation_gap", gap_sec=round(since_last, 2), positive_delta=poll_total, delayed_read=True)

        if removed or decreases:
            removed_total = sum(old_v for _k, old_v in removed) + sum(ov - nv for _k, ov, nv in decreases)
            self.observed_removed_total += removed_total
            sample = [{"day": k[0], "hour": k[1], "app": k[2], "old": ov, "new": None} for k, ov in removed[:20]]
            sample += [{"day": k[0], "hour": k[1], "app": k[2], "old": ov, "new": nv} for k, ov, nv in decreases[:20]]
            self.emit(
                "rows_removed_or_decreased",
                removed_total=removed_total,
                removed_rows=len(removed),
                decreased_rows=len(decreases),
                sample=sample[:20],
            )
            self.alert(
                "row_removed_or_decreased",
                "critical",
                f"检测到库中计数减少或行消失：共减少 {removed_total} 字（{len(removed)} 行消失，{len(decreases)} 行变小）。这通常是重置/清理/导入或换库，不是键入。",
                {"removed_total": removed_total, "removed_rows": len(removed), "decreased_rows": len(decreases), "sample": sample[:20]},
            )

        for key, old_v, new_v, delta in increases:
            day, hour, app = key
            self.delta_events += 1
            self.observed_increment += delta
            self.max_single_delta = max(self.max_single_delta, delta)
            self.delta_by_app[app] += delta
            self.delta_by_target[key] += delta
            session_hour = _local_now().strftime("%Y-%m-%d %H")
            self.delta_by_session_app[f"{session_hour} · {app}"] += delta
            self.delta_log.append((epoch, key, delta))
            fg = self.fg_app or "(unknown)"
            fg_match = fg.lower() == app.lower()
            idle = self.idle_ms
            self.emit(
                "delta",
                day=day,
                hour=hour,
                app=app,
                old=old_v,
                new=new_v,
                delta=delta,
                foreground=fg,
                fg_match=fg_match,
                idle_ms=idle,
                delayed_read=delayed,
                poll_gap_sec=round(since_last, 2),
            )
            if not delayed:
                # 连续输入段靠相邻采样的时间间隔合并；延迟补读的增量时间戳只代表「读到」的
                # 时刻，既不能自成一拍连续段，也不能和下一拍正常增量拼成一段（否则报告会把
                # 20 秒前积压的 200 字写成 1 秒内连续输入 201 字）。它只进 delayed_increment。
                self.bursts.add(epoch, key, delta, fg, fg_match, idle)

            if not delayed:
                if delta >= self.large_delta:
                    self.alert(
                        "large_delta",
                        "critical",
                        f"单次观察窗口（约 {since_last:.2f} 秒）内 {app} 增加 {delta} 字，达到阈值 {self.large_delta}；可能是异常误计，请结合当时操作核对。",
                        {"day": day, "hour": hour, "app": app, "delta": delta, "poll_gap_sec": round(since_last, 2), "foreground": fg, "idle_ms": idle, "threshold": self.large_delta},
                    )
                # 采样延迟本身会让「距上次输入」变长：容忍 1.5 秒新鲜窗口 + 本次采样间隔。
                idle_threshold = max(self.idle_alert_ms, 1500 + int(since_last * 1000) + 500)
                if idle is not None and idle >= idle_threshold:
                    self.alert(
                        "delta_while_idle",
                        "critical",
                        f"{app} 新增 {delta} 字时，系统距最后一次键鼠输入已过 {idle} ms（阈值 {idle_threshold} ms）；上屏计数不应在无输入这么久后发生。",
                        {"day": day, "hour": hour, "app": app, "delta": delta, "idle_ms": idle, "foreground": fg, "threshold": idle_threshold},
                    )
                if not fg_match and delta >= 25:
                    self.alert(
                        "app_mismatch_large",
                        "warning",
                        f"新增 {delta} 字记在 {app} 名下，但当前前台进程是 {fg}（可能刚切过窗口；若持续不符请记录）。",
                        {"day": day, "hour": hour, "app": app, "delta": delta, "foreground": fg},
                    )
                # 延迟采样里的增量不能进滚动窗口：它们被记在补读拍的时刻上，
                # 单独看不会告警，却会在下一拍正常采样时凑满窗口触发 burst_rate
                # 假严重告警（甚至带 stop_on_alert 提前结束）。报告里已单独列 delayed_increment。
                # 滚动窗口和 30 秒告警去重都按单调时钟计时：墙钟被回拨时，旧 epoch 时间戳
                # 反而比 cutoff 新，十几秒（单调时间）前的增量会一直留在窗口里凑出假
                # burst_rate；去重冷却也会因 epoch 差为负而拖长。
                self.rolling.append((mono, delta))
                cutoff = mono - self.burst_window_sec
                while self.rolling and self.rolling[0][0] < cutoff:
                    self.rolling.popleft()
                rolling_sum = sum(d for _t, d in self.rolling)
                if rolling_sum >= self.burst_limit and mono - self._last_rate_alert_mono >= 30.0:
                    self._last_rate_alert_mono = mono
                    self.alert(
                        "burst_rate",
                        "critical",
                        f"{self.burst_window_sec:.0f} 秒内累计新增达到 {rolling_sum} 字（阈值 {self.burst_limit}）；若非极速连续输入/粘贴，请核查。",
                        {"window_sec": self.burst_window_sec, "sum": rolling_sum, "threshold": self.burst_limit, "foreground": fg},
                    )
            # 即使 `stop_on_alert` 已置位，也要把同一拍里其余增长行记完再停：
            # `last_rows` 已经整表换成新快照，半途 break 会让没进 observed_increment/
            # delta_log 的行在收尾对账时变成「账不平」，报告也会少算这一拍的新增。

        if increases:
            self.maybe_write_status(force=True)

    def maybe_integrity(self, mono: float) -> None:
        if self.last_integrity_mono is not None and mono - self.last_integrity_mono < self.integrity_every_sec:
            return
        self.last_integrity_mono = mono
        try:
            result = self.db.quick_check()
        except Exception as exc:  # noqa: BLE001
            result = f"error: {exc}"
        self.last_integrity_result = result
        self.emit("integrity", phase="periodic", result=result)
        if result != "ok":
            self.alert("integrity_failed", "critical", f"周期性完整性检查未通过：{result}", {"phase": "periodic", "result": result})

    def observe(self) -> None:
        mono = time.monotonic()
        epoch = time.time()
        if self.exe is not None:
            self.poll_processes(mono)
        else:
            procs = list_processes()
            if self._track_process_enum(procs):
                assert procs is not None
                self.last_procs = procs
            self.check_exe_hash()
        self.update_foreground(mono)
        self.process_marks()
        try:
            rows = self.db.read_rows()
        except Exception as exc:  # noqa: BLE001
            self._handle_db_error(exc)
            self.maybe_write_status()
            return
        self._handle_db_success(rows, epoch, mono)
        self.maybe_integrity(mono)
        self.maybe_write_status()

    # ----- 主循环与收尾 -----
    def run(self) -> int:
        exit_code = 0
        try:
            opts = {
                "poll_ms": self.args.poll_ms,
                "duration_min": self.args.duration_min,
                "stop_file": str(self.stop_file),
                "stop_on_alert": self.stop_on_alert,
                "burst_gap_sec": self.burst_gap_sec,
                "large_delta": self.large_delta,
                "burst_window_sec": self.burst_window_sec,
                "burst_limit": self.burst_limit,
                "idle_alert_ms": self.idle_alert_ms,
                "hash_every_sec": self.hash_every_sec,
                "integrity_every_sec": self.integrity_every_sec,
                "status_every_sec": self.status_every_sec,
            }
            self.emit("start", label=self.label, session=self.out_dir.name, db=str(self.db.path), exe=str(self.exe) if self.exe else None, options=opts)
            print(f"[HANZI-WATCH] started session={self.out_dir} label={self.label!r} db={self.db.path}", flush=True)
            # 先记录可执行文件哈希基线，即使此刻进程尚未出现/稍后启动也能核对文件是否被替换。
            self.check_exe_hash(force=True)
            self.observe()
            while not self.should_stop:
                if self.stop_file.exists():
                    self.stop_reason = "stop_file"
                    break
                if self.deadline_mono is not None and time.monotonic() >= self.deadline_mono:
                    self.stop_reason = "duration_reached"
                    break
                if self.should_stop:
                    break
                # 睡到下一拍；分片睡以便 stop_file / 时长尽快生效
                target = time.monotonic() + self.poll_sec
                while True:
                    now = time.monotonic()
                    if self.should_stop:
                        break
                    if self.stop_file.exists():
                        self.stop_reason = "stop_file"
                        self.should_stop = True
                        break
                    if self.deadline_mono is not None and now >= self.deadline_mono:
                        self.stop_reason = "duration_reached"
                        self.should_stop = True
                        break
                    remain = target - now
                    if remain <= 0:
                        break
                    time.sleep(min(remain, 0.2))
                if self.should_stop or self.stop_reason is not None:
                    break
                self.observe()
            if self.stop_reason is None:
                self.stop_reason = "stopped"
        except KeyboardInterrupt:
            self.stop_reason = "keyboard_interrupt"
        except Exception as exc:  # noqa: BLE001
            self.stop_reason = "internal_error"
            exit_code = 2
            try:
                self.emit("internal_error", error=f"{type(exc).__name__}: {exc}", traceback=traceback.format_exc())
            except Exception:  # noqa: BLE001
                pass
            print(f"[HANZI-WATCH][ERROR] {type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
        finally:
            try:
                self.finalize(self.stop_reason or "stopped")
            except Exception as exc:  # noqa: BLE001
                print(f"[HANZI-WATCH][ERROR] 生成报告失败：{type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
                exit_code = 3
                try:
                    self.events_file.close()
                except Exception:  # noqa: BLE001
                    pass
        return exit_code

    def finalize(self, reason: str) -> None:
        if self._finished:
            return
        self._finished = True
        self._finalizing = True
        self.stop_reason = reason
        # 收尾前再读一次，接住最后 1 秒内到达的增量（若此前已经拿到基线）
        if self.baseline_rows is not None and reason not in ("internal_error",):
            try:
                self.observe()
            except Exception as exc:  # noqa: BLE001
                print(f"[HANZI-WATCH][WARN] 收尾读取失败：{exc}", flush=True)
        integrity_final = self.last_integrity_result
        try:
            integrity_final = self.db.quick_check()
            # 最终结论要写回 last_integrity_result：alert/最终 status.json 都读它，
            # 否则收尾查出坏库时 status 仍显示上一次周期检查的 ok。
            self.last_integrity_result = integrity_final
            self.emit("integrity", phase="final", result=integrity_final)
            if integrity_final != "ok":
                self.alert("integrity_failed", "critical", f"结束时的完整性检查未通过：{integrity_final}", {"phase": "final", "result": integrity_final})
        except Exception as exc:  # noqa: BLE001
            integrity_final = f"error: {exc}"
            self.last_integrity_result = integrity_final
            self.emit("integrity", phase="final", result=integrity_final)
            # 返回非 ok 的字符串时会发 critical 告警；quick_check 直接抛异常时同样
            # 是完整性结论不可信，不能只写进报告而漏掉告警（告警明细/计数也要一致）。
            self.alert(
                "integrity_failed",
                "critical",
                f"结束时的完整性检查失败：{integrity_final}",
                {"phase": "final", "result": integrity_final},
            )

        ended_epoch = time.time()
        mono_now = time.monotonic()
        # 时长用单调时钟：观察期间系统时钟被往回调（NTP/手动）时墙钟差会变成负数，
        # 汇报出 -99.9 秒的 duration_sec，而 status.json 的 elapsed_sec 又是正的。
        duration_sec = round(max(0.0, mono_now - self.started_mono), 1)
        if self.fg_app is not None and self.fg_since_mono is not None:
            self.fg_durations[self.fg_app] += max(0.0, mono_now - self.fg_since_mono)
            # 不把 fg_since_mono 改成收尾时刻：status.json 的 foreground.since 是「这个前台
            # 从什么时候开始」，写成停止时刻会让最终状态报一个假起始时间。
        rows_final = self.last_rows if self.last_rows is not None else (self.baseline_rows or {})
        today = self._now_today()
        final_summary = summarize_rows(rows_final, today)
        baseline_total = sum(self.baseline_rows.values()) if self.baseline_rows is not None else None
        expected_total = None if baseline_total is None else baseline_total + self.observed_increment - self.observed_removed_total
        accounting_holds = expected_total is not None and expected_total == final_summary["total"]
        if expected_total is not None and not accounting_holds:
            self.alert(
                "accounting_mismatch",
                "warning",
                f"观测增量账不平：基线 {baseline_total} + 新增 {self.observed_increment} - 减少 {self.observed_removed_total} = {expected_total}，但库内最终合计为 {final_summary['total']}（可能有未捕获的库替换/写入）。",
                {"baseline_total": baseline_total, "observed_increment": self.observed_increment, "observed_removed_total": self.observed_removed_total, "expected_total": expected_total, "final_total": final_summary["total"]},
            )

        # 标记区间：每个标记之后到下一个标记之前累计新增
        marks_out: list[dict[str, Any]] = []
        sorted_marks = sorted(self.marks, key=lambda m: m["ts"])
        for idx, m in enumerate(sorted_marks):
            end_ts = sorted_marks[idx + 1]["ts"] if idx + 1 < len(sorted_marks) else float("inf")
            by_app: dict[str, int] = defaultdict(int)
            total = 0
            for ts, key, delta in self.delta_log:
                if m["ts"] <= ts < end_ts:
                    total += delta
                    by_app[key[2]] += delta
            marks_out.append({"ts": m["ts"], "iso": m["iso"], "mark": m["mark"], "increment_before_next_mark": total, "by_app": dict(by_app)})

        by_target = [
            {"day": d, "hour": h, "app": a, "count": c}
            for (d, h, a), c in sorted(self.delta_by_target.items(), key=lambda kv: (-kv[1], kv[0]))
        ]
        bursts_public = [BurstTracker.public(b) for b in self.bursts.bursts]
        top_bursts = sorted(bursts_public, key=lambda b: (-b["total"], b["start"]))[:12]
        fg_top = [
            {"app": app, "seconds": round(sec, 1)}
            for app, sec in sorted(self.fg_durations.items(), key=lambda kv: (-kv[1], kv[0]))[:8]
        ]
        crit = [a for a in self.alerts if a["severity"] == "critical"]
        warn = [a for a in self.alerts if a["severity"] == "warning"]
        summary = {
            "session": self.out_dir.name,
            "label": self.label,
            "stop_reason": reason,
            "started_at": self.started_iso,
            "ended_at": iso_from_epoch(ended_epoch),
            "duration_sec": duration_sec,
            "db_path": str(self.db.path),
            "exe_path": str(self.exe) if self.exe else None,
            "exe_sha256_at_start": self.exe_hash_start,
            "exe_sha256_current": self.exe_hash_current,
            "exe_hash_ok": self.exe_hash_ok,
            "baseline": self.baseline_summary,
            "final": final_summary,
            "integrity_final": integrity_final,
            "observed_increment": self.observed_increment,
            "max_single_delta": self.max_single_delta,
            "observed_removed_total": self.observed_removed_total,
            "net_change": None if baseline_total is None else final_summary["total"] - baseline_total,
            "accounting_holds": accounting_holds,
            "delta_events": self.delta_events,
            "burst_count": len(bursts_public),
            "burst_total": sum(b["total"] for b in bursts_public),
            "largest_burst": max((b["total"] for b in bursts_public), default=0),
            "delta_by_app": dict(sorted(self.delta_by_app.items(), key=lambda kv: (-kv[1], kv[0]))),
            "delta_by_target": by_target,
            "top_bursts": top_bursts,
            "alerts": self.alerts,
            "critical_count": len(crit),
            "warning_count": len(warn),
            "marks": marks_out,
            "foreground_seconds": fg_top,
            "foreground_changes": self.fg_changes,
            "delayed_polls": self.delayed_polls,
            "delayed_increment": self.delayed_increment,
            "db_error_count": self.db_error_count,
            "process_event_count": self.process_count,
            "process_enum_failures": self.process_enum_failures,
            "process_pids": list(self.pids),
            "process_paths": dict(self.paths),
            "options": {
                "poll_ms": self.args.poll_ms,
                "duration_min": self.args.duration_min,
                "stop_on_alert": self.stop_on_alert,
                "large_delta": self.large_delta,
                "burst_window_sec": self.burst_window_sec,
                "burst_limit": self.burst_limit,
                "idle_alert_ms": self.idle_alert_ms,
            },
        }
        # 收尾的每一步都单独保护：即使报告渲染/写入或状态刷新出意外，summary 与已落盘事件仍可读，
        # 事后可用 --repair-session <输出目录> 从 summary.json 补出 report.md 与停止状态。
        try:
            report = render_report(summary)
        except Exception as exc:  # noqa: BLE001
            # 这里原写成 {title}：title 只是 render_report 的局部变量，渲染一抛异常，
            # 兜底分支自己再抛 NameError，summary.json / 报告 / stop 事件全写不出去。
            fallback_title = self.label or self.out_dir.name or "汉字统计观察"
            report = f"# 汉字统计日常监测报告 — {fallback_title}\n\n报告渲染失败：{type(exc).__name__}: {exc}\n\n完整原始汇总见同目录 summary.json。\n"
            print(f"[HANZI-WATCH][ERROR] 报告渲染失败：{type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
        try:
            write_json_atomic(self.out_dir / "summary.json", summary)
        except Exception as exc:  # noqa: BLE001
            print(f"[HANZI-WATCH][ERROR] 写 summary.json 失败：{type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
        report_tmp = self.out_dir / "report.md.tmp"
        try:
            report_tmp.write_text(report, encoding="utf-8")
            os.replace(report_tmp, self.out_dir / "report.md")
        except Exception as exc:  # noqa: BLE001
            print(f"[HANZI-WATCH][ERROR] 写 report.md 失败：{type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
        try:
            self.emit("stop", reason=reason, duration_sec=summary["duration_sec"], observed_increment=self.observed_increment, alerts=len(self.alerts), critical=len(crit), warning=len(warn), accounting_holds=accounting_holds, report=str(self.out_dir / "report.md"))
        except Exception:  # noqa: BLE001
            pass
        try:
            write_json_atomic(self.out_dir / "status.json", {**self.status_payload("stopped"), "stop_reason": reason, "stopped_at": summary["ended_at"]})
        except Exception as exc:  # noqa: BLE001
            print(f"[HANZI-WATCH][ERROR] 写最终 status.json 失败：{type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
        try:
            self.events_file.close()
        except Exception:  # noqa: BLE001
            pass
        print(
            f"[HANZI-WATCH] stopped reason={reason} duration={summary['duration_sec']}s observed_increment={self.observed_increment} alerts={len(self.alerts)} (critical={len(crit)}, warning={len(warn)}) report={self.out_dir / 'report.md'}",
            flush=True,
        )


# ---------------------------------------------------------------------------
# Markdown 报告
# ---------------------------------------------------------------------------
def _md_escape(text: Any) -> str:
    # 反斜杠必须先翻倍再转义竖线：否则原文里的 `\|` 会变成 `\\|`，Markdown 把
    # 第一个反斜杠转义成字面量后，竖线仍是列分隔符，整张表错列。换行符也清掉，
    # 含 CRLF 的标记不能把单元格拆开。
    return (
        str(text)
        .replace("\\", "\\\\")
        .replace("|", "\\|")
        .replace("\r\n", " ")
        .replace("\r", " ")
        .replace("\n", " ")
    )


def _fmt_duration(seconds: float) -> str:
    seconds = max(0, int(round(seconds)))
    h, rem = divmod(seconds, 3600)
    m, s = divmod(rem, 60)
    if h:
        return f"{h} 小时 {m} 分 {s} 秒"
    if m:
        return f"{m} 分 {s} 秒"
    return f"{s} 秒"


def _percents(counts: list[int], total: int) -> list[float]:
    """把各应用新增字数换成合计恰为 100.0% 的一位小数占比（最大余数法）。

    逐行 `cnt * 100 / total` 各自四舍五入时，6 个等量应用各报 16.7%，合计 100.2%，
    与报告同页「逐拍正增量之和 / 账一致」对不上。先按 0.1% 整数分配，再把不能整除的
    剩余单位按余数从大到小（并列按原顺序）各补 1，保证显示合计恒为 100.0%。
    """
    if total <= 0 or not counts:
        return [0.0 for _ in counts]
    units = [c * 1000 for c in counts]
    tenths = [u // total for u in units]
    remaining = 1000 - sum(tenths)
    order = sorted(range(len(counts)), key=lambda i: (-(units[i] % total), i))
    for i in order[: max(0, remaining)]:
        tenths[i] += 1
    return [t / 10.0 for t in tenths]


def render_report(s: dict[str, Any]) -> str:
    L: list[str] = []
    title = s.get("label") or s.get("session") or "汉字统计观察"
    L.append(f"# 汉字统计日常监测报告 — {title}")
    L.append("")
    L.append(f"- 会话目录：`{s['session']}`")
    L.append(f"- 时间：{s['started_at']} → {s['ended_at']}（{_fmt_duration(s['duration_sec'])}）")
    L.append(f"- 停止原因：`{s['stop_reason']}`")
    L.append(f"- 数据源（只读）：`{s['db_path']}`")
    if s.get("exe_path"):
        L.append(f"- 监视程序：`{s['exe_path']}`")
        L.append(f"- 程序 SHA-256：开始时 `{s.get('exe_sha256_at_start') or '未取到'}`；结束时 `{s.get('exe_sha256_current') or '未取到'}`")
    L.append("")
    crit = s.get("critical_count", 0)
    warn = s.get("warning_count", 0)
    if crit == 0 and warn == 0:
        verdict = "**未触发任何告警。**"
    elif crit == 0:
        verdict = f"**未触发严重告警；有 {warn} 条提示级告警，见下方明细。**"
    else:
        verdict = f"**触发 {crit} 条严重告警、{warn} 条提示级告警，见下方明细；告警是启发式提示，需要结合当时操作判断。**"
    L.append("## 结论摘要")
    L.append("")
    L.append(f"- {verdict}")
    if s.get("baseline"):
        b = s["baseline"]
        f = s["final"]
        L.append(f"- 观察期间库内新增（逐拍正增量之和）：**{s['observed_increment']} 字**，分布在 {s['delta_events']} 次采样增量、{s['burst_count']} 段连续输入中；最大单次采样增量 {s.get('max_single_delta', 0)} 字。")
        L.append(f"- 库合计：{b['total']} → {f['total']} 字（净变化 {s['net_change']:+d}）；作为对照，观察期开始时当日（{b['today_day']}）已记录 {b['today']} 字，结束时当日已记录 {f['today']} 字。")
        L.append(f"- 观察期间检测到计数减少/行消失合计：{s['observed_removed_total']} 字；增减记账{'一致' if s['accounting_holds'] else '不一致'}。")
        L.append(f"- 结束时库完整性检查：`{s['integrity_final']}`。")
    else:
        L.append("- 未能取得初始基线；本报告只包含进程/标记等有限信息。")
    if s.get("delayed_polls"):
        L.append(f"- 有 {s['delayed_polls']} 次采样间隔超过预期（监测进程被挂起或数据库短暂不可读），期间累计新增 {s['delayed_increment']} 字不参与大增量/空闲/短时高速告警判断，也不纳入连续输入段，单独列出。")
    L.append("")

    L.append("## 按应用汇总（观察期间新增）")
    L.append("")
    if s.get("delta_by_app"):
        L.append("| 应用 | 新增字数 | 占比 |")
        L.append("|---|---:|---:|")
        total = max(1, s["observed_increment"])
        perc = _percents(list(s["delta_by_app"].values()), total)
        for (app, cnt), pct in zip(s["delta_by_app"].items(), perc):
            L.append(f"| {_md_escape(app)} | {cnt} | {pct:.1f}% |")
    else:
        L.append("观察期间没有检测到任何计数增量。")
    L.append("")

    L.append("## 按库内时段汇总（观察期间新增）")
    L.append("")
    if s.get("delta_by_target"):
        L.append("| 本地日期 | 小时 | 应用 | 新增字数 |")
        L.append("|---|---:|---|---:|")
        for t in s["delta_by_target"]:
            L.append(f"| {t['day']} | {t['hour']:02d} 时 | {_md_escape(t['app'])} | {t['count']} |")
    else:
        L.append("无。")
    L.append("")

    L.append("## 连续输入段（按总字数前 12）")
    L.append("")
    if s.get("top_bursts"):
        L.append("| 开始 | 结束 | 应用 | 库内时段 | 字数 | 采样次数 | 单次最大 | 空闲最大(ms) | 前台匹配/不匹配 | 当时前台进程 |")
        L.append("|---|---|---|---|---:|---:|---:|---:|---|---|")
        for b in s["top_bursts"]:
            fgs = ", ".join(_md_escape(x) for x in b["foregrounds"])
            L.append(f"| {b['start']} | {b['end']} | {_md_escape(b['app'])} | {b['day']} {b['hour']:02d} 时 | {b['total']} | {b['events']} | {b['max_single_delta']} | {b['max_idle_ms']} | {b['fg_matches']}/{b['fg_mismatch']} | {fgs} |")
    else:
        L.append("无。")
    L.append("")

    L.append("## 告警明细")
    L.append("")
    if s.get("alerts"):
        for a in s["alerts"]:
            L.append(f"- **[{a['severity']}] {a['kind']}** · {a['iso']} · {a['message']}")
            if a.get("details"):
                L.append(f"  - 细节：`{json.dumps(a['details'], ensure_ascii=False)}`")
    else:
        L.append("无。")
    L.append("")

    L.append("## 场景标记时间线")
    L.append("")
    if s.get("marks"):
        L.append("| 标记时间 | 场景 | 该标记后到下一标记前新增 | 应用分布 |")
        L.append("|---|---|---:|---|")
        for m in s["marks"]:
            dist = ", ".join(f"{_md_escape(a)} {c}" for a, c in m.get("by_app", {}).items()) or "—"
            L.append(f"| {m['iso']} | {_md_escape(m['mark'])} | {m.get('increment_before_next_mark', 0)} | {dist} |")
        L.append("")
        L.append("> 标记用于把您的实际操作与观察到的增量对齐；“之后新增”按观察器看到行变化的时刻统计，与按键时刻可能相差最多一个轮询间隔。")
    else:
        L.append("本次没有场景标记。")
    L.append("")

    L.append("## 当时前台应用停留时长（进程名，前 8）")
    L.append("")
    if s.get("foreground_seconds"):
        L.append("| 前台进程 | 秒 |")
        L.append("|---|---:|")
        for f in s["foreground_seconds"]:
            L.append(f"| {_md_escape(f['app'])} | {f['seconds']} |")
        L.append("")
        L.append(f"前台进程切换次数：{s.get('foreground_changes', 0)}。")
    else:
        L.append("无。")
    L.append("")

    L.append("## 观察方法与边界")
    L.append("")
    L.append("- 只读观察 `focusflow_hanzi.db` 的行级计数变化（每行 = 本地日期 × 小时 × 应用进程名），不修改库文件；数据库以只读 URI + `query_only` 打开。")
    L.append("- 只记录进程名与系统空闲时长，不读取窗口标题、屏幕内容、按键序列、剪贴板或输入法原文。")
    L.append("- “单次大增量”“空闲时新增”“短时高速累计”“计数减少/行消失”“进程消失/重启”“可执行文件哈希变化”“完整性检查失败”是**疑似异常**，不是最终结论；请结合场景标记、是否刚执行清理/重置/导入/升级、是否锁屏或休眠等上下文判断。")
    L.append("- 本观察器不合成任何键盘/鼠标输入。它只被动接收真实使用产生的计数；标记由观察者或用户在操作前用 `--mark` 写入。")
    L.append("- 库只有小时级聚合，且每次上屏立即提交；观察器轮询间隔内发生的真实输入会被聚合为一次或多次增量，无法从库反推具体内容或按键。")
    L.append("")
    return "\n".join(L) + "\n"


# ---------------------------------------------------------------------------
# CLI 动作
# ---------------------------------------------------------------------------
def expand_configured_data_home(configured: str, app_dir: Path) -> Path:
    """把 `[paths] data_home` 展开成绝对路径，与 core `paths::expand_configured_dir` 同一口径。

    相对路径以程序目录为基准；Windows 的盘符相对 `C:foo` 与根相对 `\\foo` 不是相对路径。
    观察器若直接把 `data_home` 交给 `Path`，相对写法会按启动时的 cwd 解析，去读一个不存在的
    位置（随后悄悄回落到仓库/data 或别的候选）。
    """
    raw = configured.strip()
    p = Path(raw)
    if p.is_absolute():
        return p
    if IS_WINDOWS:
        drive, tail = os.path.splitdrive(raw)
        if drive:
            return Path(drive + os.sep) / tail.lstrip("\\/")
        if raw.startswith(("\\", "/")):
            app_drive, _ = os.path.splitdrive(str(app_dir))
            return Path(app_drive + os.sep) / raw.lstrip("\\/")
    return app_dir / raw


def _ini_paths_data_home(text: str) -> str:
    """按 core config::parse_ini 的口径从 config.ini 取 [paths] data_home。

    不用 configparser：它保留值两侧的成对双引号（core 会去掉）、把 : 也当分隔符
    （core 只认 =）、重复键或无等号杂行会抛异常被整份跳过（core 是重复键后者胜、
    无 = 的行忽略）。监测器必须和 core 读同一个库，同一份 config.ini 不能有两个结论。
    """
    if text.startswith("\ufeff"):
        text = text[1:]
    section: str | None = None
    data_home: str | None = None
    for raw_line in _split_record_lines(text):
        line = raw_line.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("["):
            close = line.find("]")
            if close != -1:
                tail = line[close + 1 :].strip()
                if not tail or tail.startswith(("#", ";")):
                    section = line[1:close].strip()
                    continue
        if section != "paths":
            continue
        eq = line.find("=")
        if eq == -1:
            continue
        if line[:eq].strip().lower() != "data_home":
            continue
        val = line[eq + 1 :].strip()
        if len(val) >= 2 and val.startswith('"') and val.endswith('"'):
            val = val[1:-1]
        data_home = val
    return (data_home or "").strip()


def resolve_db_path(args: argparse.Namespace) -> Path:
    if args.db:
        return Path(args.db).expanduser()
    env_db = os.environ.get("FOCUSFLOW_HANZI_DB")
    if env_db:
        return Path(env_db).expanduser()
    cfg_candidates: list[Path] = []
    if getattr(args, "config", None):
        cfg_candidates.append(Path(args.config))
    env_cfg = os.environ.get("FOCUSFLOW_CONFIG")
    if env_cfg:
        cfg_candidates.append(Path(env_cfg))
    cfg_candidates += [SCRIPT_REPO / "config.ini"]
    for cfg_path in cfg_candidates:
        cfg_path = cfg_path.expanduser()
        if not cfg_path.is_file():
            continue
        try:
            text = cfg_path.read_text(encoding="utf-8-sig")
        except (OSError, UnicodeDecodeError):
            continue
        data_home = _ini_paths_data_home(text)
        # 第一份读得出来的配置就是权威来源（--config > FOCUSFLOW_CONFIG > 仓库）：
        # 不能因为它的库暂时不存在就跳到下一候选 —— 那会让显式指定的配置失效，
        # 静默监视另一个目录里的库；库缺失应在读取时报错。
        app_dir = cfg_path.resolve().parent
        if data_home:
            return expand_configured_data_home(data_home, app_dir) / "data" / DB_FILE
        return app_dir / "data" / DB_FILE
    return SCRIPT_REPO / "data" / DB_FILE


def cmd_mark(text: str, session_dir: str) -> int:
    out = Path(session_dir)
    if out.exists() and not out.is_dir():
        print(f"[HANZI-WATCH][ERROR] 会话输出路径不是目录：{out}", file=sys.stderr)
        return 2
    try:
        out.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        # 父路径是普通文件等：mkdir 抛 FileExistsError/NotADirectoryError，不能裸 traceback。
        print(f"[HANZI-WATCH][ERROR] 无法创建会话目录：{out}（{exc}）", file=sys.stderr)
        return 2
    rec = {"ts": time.time(), "iso": iso_now(), "mark": text}
    marks_path = out / "marks.jsonl"
    prefix_newline = False
    if marks_path.is_file():
        try:
            raw = marks_path.read_bytes()
            prefix_newline = bool(raw) and not raw.endswith((b"\n", b"\r"))
        except OSError:
            prefix_newline = False
    try:
        with open(marks_path, "a", encoding="utf-8") as f:
            # 上次写标记时中途崩掉可能留下没有换行的半行；直接追加会把新标记粘在半行后面，
            # 两条都变坏而被 process_marks 跳过。先补换行，把已坏的半行与这条合法记录隔开。
            if prefix_newline:
                f.write("\n")
            f.write(json.dumps(rec, ensure_ascii=False) + "\n")
            f.flush()
            os.fsync(f.fileno())
    except OSError as exc:
        # 会话目录里的 marks.jsonl 是目录/只读/被占用时，写标记命令不能直接 traceback。
        print(f"[HANZI-WATCH][ERROR] 写标记失败（{marks_path}）：{exc}", file=sys.stderr)
        return 1
    print(f"[HANZI-WATCH] mark recorded at {rec['iso']}: {text}")
    return 0


def cmd_once(args: argparse.Namespace) -> int:
    db_path = resolve_db_path(args)
    db = DBReader(db_path)
    exe = Path(args.exe).expanduser() if args.exe else None
    procs = list_processes()
    pids: list[int] = []
    paths: dict[str, str | None] = {}
    exe_hash = None
    exe_hash_error = None
    exe_exists = exe.is_file() if exe is not None else None
    exe_missing_error = None
    if exe_exists is False:
        # 显式指定了 --exe 却找不到文件：与「存在但读不了」一样是诊断失败，
        # 不能因为下面 pids 恰好为空而只退 2（或名字碰巧匹配时退 0 且 ok=true）。
        exe_missing_error = f"被监视程序不存在或不是普通文件：{exe}"
    if exe_exists:
        try:
            exe_hash = file_sha256(exe)
        except OSError as exc:
            # 指定了存在的 exe 却读不了：不能静默输出 null，让诊断以为只是没取到。
            exe_hash_error = f"{type(exc).__name__}: {exc}"
    if procs is not None:
        target = (exe.name if exe else "FocusFlow.exe").lower()
        pids = sorted(pid for pid, name in procs.items() if name.lower() == target)
        paths = {str(pid): process_image_path(pid) for pid in pids}
        fg_pid = foreground_pid()
        fg = procs.get(fg_pid, f"pid:{fg_pid}") if fg_pid else "(none)"
    else:
        fg = "(process-enum-failed)"
    try:
        rows = db.read_rows()
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"ok": False, "error": f"{type(exc).__name__}: {exc}", "db": str(db_path)}, ensure_ascii=False))
        return 1
    try:
        integrity = db.quick_check()
    except Exception as exc:  # noqa: BLE001
        integrity = f"error: {type(exc).__name__}: {exc}"
    today = _local_now().strftime("%Y-%m-%d")
    integrity_ok = integrity == "ok"
    procs_ok = procs is not None
    ok_all = integrity_ok and procs_ok and exe_hash_error is None and exe_missing_error is None
    out = {
        "ok": ok_all,
        "checked_at": iso_now(),
        "db": {"path": str(db_path), "read_only": True, "integrity": integrity, **summarize_rows(rows, today)},
        "process": {"enumeration_ok": procs_ok, "watched_exe": str(exe) if exe else None, "exe_exists": exe_exists, "pids": pids, "paths": paths, "exe_sha256": exe_hash, "exe_sha256_error": exe_hash_error},
        "foreground_app": fg,
        "idle_ms": idle_ms(),
    }
    problems: list[str] = []
    if not integrity_ok:
        # `--once` 是诊断命令：读得出部分行不等于库健康，完整性没过不能报 ok 并退 0。
        problems.append(f"数据库完整性检查未通过：{integrity}")
    if not procs_ok:
        # 前台应用这一格填的是 process-enum-failed：诊断项没测成，同样不能算整体 ok。
        problems.append("进程枚举失败：无法确认 FocusFlow 进程与前台应用")
    if exe_hash_error is not None:
        problems.append(f"读取被监视程序哈希失败：{exe_hash_error}")
    if exe_missing_error is not None:
        problems.append(exe_missing_error)
    if problems:
        out["error"] = "；".join(problems)
    print(json.dumps(out, ensure_ascii=False, indent=2))
    if not ok_all:
        return 1
    return 0 if (not exe or pids) else 2


def cmd_self_test() -> int:
    checks = 0

    def ok(name: str, cond: bool, detail: Any = "") -> None:
        nonlocal checks
        if not cond:
            raise AssertionError(f"self-test failed: {name} {detail}")
        checks += 1
        print(f"  ok {checks:02d} {name}")

    print("[self-test] pure logic")
    old = {("2026-12-20", 1, "a.exe"): 10, ("2026-12-19", 23, "b.exe"): 5}
    new = {("2026-12-20", 1, "a.exe"): 13, ("2026-12-19", 23, "b.exe"): 2, ("2026-12-20", 2, "c.exe"): 4}
    inc, dec, rem = diff_rows(old, new)
    ok("diff increases sorted", [(k, d) for k, _o, _n, d in inc] == [(("2026-12-20", 1, "a.exe"), 3), (("2026-12-20", 2, "c.exe"), 4)], inc)
    ok("diff decreases", dec == [(("2026-12-19", 23, "b.exe"), 5, 2)], dec)
    ok("diff removals none", rem == [], rem)
    inc2, dec2, rem2 = diff_rows(new, old)
    ok("reverse diff: increases/decreases/removal separated", [(k[2], d) for k, _o, _n, d in inc2] == [("b.exe", 3)] and dec2 == [(("2026-12-20", 1, "a.exe"), 13, 10)] and rem2 == [(("2026-12-20", 2, "c.exe"), 4)], (inc2, dec2, rem2))
    summ = summarize_rows(new, "2026-12-20")
    ok("summary totals", summ["rows"] == 3 and summ["total"] == 19 and summ["today"] == 17 and summ["by_app"]["c.exe"] == 4, summ)
    bt = BurstTracker(gap_sec=3.0)
    bt.add(100.0, ("2026-12-20", 1, "a.exe"), 2, "a.exe", True, 100)
    bt.add(101.0, ("2026-12-20", 1, "a.exe"), 3, "a.exe", True, 200)
    bt.add(103.0, ("2026-12-20", 1, "a.exe"), 4, "b.exe", False, 50)
    ok("burst merges within gap", len(bt.bursts) == 1 and bt.bursts[0]["total"] == 9 and bt.bursts[0]["fg_mismatch"] == 1, bt.bursts)
    # 墙钟被往回调时，后到的早时间戳不能并进前一段（否则 end_ts < start_ts，duration 为负）。
    bt_back = BurstTracker(gap_sec=3.0)
    bt_key = ("2026-12-20", 1, "a.exe")
    bt_now = time.time()
    bt_back.add(bt_now + 3.0, bt_key, 2, "a.exe", True, 100)
    bt_back.add(bt_now, bt_key, 3, "a.exe", True, 200)
    bt_back_pub = [BurstTracker.public(b) for b in bt_back.bursts]
    ok(
        "backward clock timestamp starts a new burst with non-negative duration",
        len(bt_back.bursts) == 2
        and [b["total"] for b in bt_back_pub] == [2, 3]
        and all(b["duration_sec"] >= 0 for b in bt_back_pub),
        bt_back_pub,
    )

    print("[self-test] sqlite fixture + live loop")
    with tempfile.TemporaryDirectory(prefix="ff_hanzi_watch_selftest_") as td:
        td_path = Path(td)
        db_file = td_path / DB_FILE
        conn = sqlite3.connect(db_file)
        conn.execute("CREATE TABLE hanzi_counts (day TEXT NOT NULL, hour INTEGER NOT NULL, app TEXT NOT NULL, count INTEGER NOT NULL CHECK (count > 0), PRIMARY KEY (day, hour, app)) WITHOUT ROWID")
        day = _local_now().strftime("%Y-%m-%d")
        conn.execute("INSERT INTO hanzi_counts VALUES (?,?,?,?)", (day, 1, "selftest.exe", 10))
        conn.execute("INSERT INTO hanzi_counts VALUES (?,?,?,?)", (day, 1, "other.exe", 5))
        conn.commit()
        conn.close()
        reader = DBReader(db_file)
        rows = reader.read_rows()
        ok("read-only reader reads fixture", rows[(day, 1, "selftest.exe")] == 10 and sum(rows.values()) == 15)
        ok("quick_check ok", reader.quick_check() == "ok", reader.quick_check())
        # 只读连接不得能写
        readonly_blocked = False
        try:
            c = reader._connect()
            try:
                c.execute("INSERT INTO hanzi_counts VALUES (?,?,?,?)", (day, 2, "evil.exe", 1))
                c.commit()
            finally:
                c.close()
        except sqlite3.OperationalError:
            readonly_blocked = True
        ok("reader connection rejects writes", readonly_blocked)

        out_dir = td_path / "session"
        ns = argparse.Namespace(
            poll_ms=80,
            duration_min=0.035,
            stop_file=str(td_path / "stop.flag"),
            stop_on_alert=False,
            burst_gap_sec=0.5,
            large_delta=80,
            burst_window_sec=10.0,
            burst_limit=100000,
            idle_alert_ms=10**12,
            hash_every_sec=5.0,
            integrity_every_sec=5.0,
            status_every_sec=0.1,
            label="self-test",
        )
        mon = Monitor(ns, reader, out_dir, exe=None)

        def writer() -> None:
            time.sleep(0.25)
            c = sqlite3.connect(db_file, timeout=5.0)
            c.execute("UPDATE hanzi_counts SET count = count + 3 WHERE app = 'selftest.exe'")
            c.commit()
            time.sleep(0.25)
            c.execute("UPDATE hanzi_counts SET count = count + 90 WHERE app = 'other.exe'")
            c.commit()
            time.sleep(0.25)
            c.execute("DELETE FROM hanzi_counts WHERE app = 'other.exe'")
            c.commit()
            time.sleep(0.25)
            c.execute("INSERT INTO hanzi_counts VALUES (?,?,?,?)", (day, 2, "new.exe", 4))
            c.commit()
            c.close()
            mark = {"ts": time.time(), "iso": iso_now(), "mark": "self-test 唯一标记"}
            with open(out_dir / "marks.jsonl", "a", encoding="utf-8") as f:
                f.write("not-a-json\n")  # 已换行的坏行：应跳过且不妨碍后面的合法标记
                f.write(json.dumps(mark, ensure_ascii=False) + "\n")

        th = threading.Thread(target=writer, daemon=True)
        th.start()
        rc = mon.run()
        th.join(timeout=2.0)
        ok("loop exits cleanly", rc == 0 and mon.stop_reason == "duration_reached", (rc, mon.stop_reason))
        summary = json.loads((out_dir / "summary.json").read_text(encoding="utf-8"))
        kinds = [a["kind"] for a in summary["alerts"]]
        ok("increments observed", summary["observed_increment"] == 97, summary["observed_increment"])
        ok("large delta alert", "large_delta" in kinds, kinds)
        ok("removal alert", "row_removed_or_decreased" in kinds, kinds)
        ok("accounting holds", summary["accounting_holds"] is True and summary["net_change"] == 2 and summary["observed_removed_total"] == 95, (summary["accounting_holds"], summary["net_change"], summary["observed_removed_total"]))
        ok("mark captured with interval increment", len(summary["marks"]) == 1 and summary["marks"][0]["mark"] == "self-test 唯一标记" and summary["marks"][0]["increment_before_next_mark"] >= 0, summary["marks"])
        events_text = (out_dir / "events.jsonl").read_text(encoding="utf-8")
        ok("malformed complete mark line skipped without blocking later marks", '"kind":"mark_invalid"' in events_text and len(summary["marks"]) == 1, summary["marks"])
        ok("report generated", (out_dir / "report.md").is_file() and "汉字统计日常监测报告" in (out_dir / "report.md").read_text(encoding="utf-8"))
        ok("events contain delta/burst? delta lines", sum(1 for line in (out_dir / "events.jsonl").read_text(encoding="utf-8").splitlines() if '"kind":"delta"' in line) >= 3)
        ok("status stopped", json.loads((out_dir / "status.json").read_text(encoding="utf-8"))["state"] == "stopped")
        ok("baseline snapshot written", json.loads((out_dir / "baseline.json").read_text(encoding="utf-8"))["summary"]["total"] == 15)
        # stop_on_alert：同一拍里两行都增长、第一行已触发 critical 时，余下的增长仍要
        # 计入 observed_increment / 报告，不能半途 break 造成账不平。
        stop_db = td_path / "stop_on_alert.db"
        c = sqlite3.connect(stop_db)
        c.execute("CREATE TABLE hanzi_counts (day TEXT NOT NULL, hour INTEGER NOT NULL, app TEXT NOT NULL, count INTEGER NOT NULL CHECK (count > 0), PRIMARY KEY (day, hour, app)) WITHOUT ROWID")
        c.execute("INSERT INTO hanzi_counts VALUES (?,?,?,?)", (day, 1, "a.exe", 1))
        c.execute("INSERT INTO hanzi_counts VALUES (?,?,?,?)", (day, 1, "b.exe", 1))
        c.commit()
        stop_ns = argparse.Namespace(**{**vars(ns), "stop_on_alert": True, "large_delta": 5})
        stop_mon = Monitor(stop_ns, DBReader(stop_db), td_path / "session_stop", exe=None)
        stop_mon.observe()
        c.execute("UPDATE hanzi_counts SET count = count + 10 WHERE app IN ('a.exe','b.exe')")
        c.commit()
        c.close()
        stop_mon.observe()
        stop_summary = None
        if stop_mon.should_stop:
            stop_mon.finalize(stop_mon.stop_reason or "stopped")
            stop_summary = json.loads((td_path / "session_stop" / "summary.json").read_text(encoding="utf-8"))
        ok(
            "stop_on_alert still accounts every increase in the same poll",
            stop_summary is not None
            and stop_summary["observed_increment"] == 20
            and stop_summary["net_change"] == 20
            and stop_summary["accounting_holds"] is True
            and [a["kind"] for a in stop_summary["alerts"]].count("accounting_mismatch") == 0,
            None if stop_summary is None else (stop_summary["observed_increment"], stop_summary["net_change"], stop_summary["accounting_holds"], [a["kind"] for a in stop_summary["alerts"]]),
        )
        app_dir = td_path / "app"
        cfg_ok = (
            expand_configured_data_home("MyData", app_dir) == app_dir / "MyData"
            and expand_configured_data_home(str(td_path / "absolute"), app_dir) == td_path / "absolute"
        )
        if IS_WINDOWS:
            cfg_ok = cfg_ok and expand_configured_data_home("D:rel", app_dir) == Path("D:" + os.sep + "rel")
            app_drive, _ = os.path.splitdrive(str(app_dir))
            cfg_ok = cfg_ok and expand_configured_data_home(os.sep + "rooted", app_dir) == Path(app_drive + os.sep) / "rooted"
        ok(
            "configured data_home expands against app dir (relative/absolute/drive/root)",
            cfg_ok,
            (str(expand_configured_data_home("MyData", app_dir)), str(expand_configured_data_home("D:rel", app_dir))),
        )
        # 显式 --config 的库暂时不存在时，不能落到环境变量里另一份 config 的库。
        cfg1_dir = td_path / "cfg1"
        cfg1_dir.mkdir()
        cfg1 = cfg1_dir / "config.ini"
        cfg1.write_text("[paths]\ndata_home = MissingHome\n", encoding="utf-8")
        cfg2_dir = td_path / "cfg2"
        cfg2_data = cfg2_dir / "Other" / "data"
        cfg2_data.mkdir(parents=True)
        sqlite3.connect(cfg2_data / DB_FILE).close()
        cfg2 = cfg2_dir / "config.ini"
        cfg2.write_text("[paths]\ndata_home = Other\n", encoding="utf-8")
        env_db_saved = os.environ.pop("FOCUSFLOW_HANZI_DB", None)
        env_cfg_saved = os.environ.get("FOCUSFLOW_CONFIG")
        resolved_cfg = None
        try:
            os.environ["FOCUSFLOW_CONFIG"] = str(cfg2)
            resolved_cfg = resolve_db_path(argparse.Namespace(db=None, config=str(cfg1)))
        finally:
            if env_db_saved is not None:
                os.environ["FOCUSFLOW_HANZI_DB"] = env_db_saved
            if env_cfg_saved is None:
                os.environ.pop("FOCUSFLOW_CONFIG", None)
            else:
                os.environ["FOCUSFLOW_CONFIG"] = env_cfg_saved
        ok(
            "explicit --config stays authoritative even when its DB does not exist yet",
            resolved_cfg == cfg1_dir / "MissingHome" / "data" / DB_FILE,
            resolved_cfg,
        )
        # 监测器解析 config.ini 必须与 core config::parse_ini 同口径：成对双引号去掉、
        # 重复键后者胜、只有 = 是分隔符、无等号杂行忽略；不能同一份配置读出两个库。
        ini_dir = td_path / "cfg_ini_parity"
        ini_dir.mkdir()
        ini_file = ini_dir / "config.ini"
        expected_ini_db = ini_dir / "MyData" / "data" / DB_FILE
        ini_cases = [
            '[paths]\ndata_home = "MyData"\n',
            "[paths]\ndata_home = Wrong\ndata_home = MyData\n",
            "[paths]\nthis is a stray line\ndata_home = MyData\n",
            "[paths]\ndata_home: Wrong\n[gui]\ntheme = dark\n[paths]\ndata_home = MyData\n",
        ]
        saved_env_db = os.environ.pop("FOCUSFLOW_HANZI_DB", None)
        try:
            ini_results = []
            for ini_text in ini_cases:
                ini_file.write_text(ini_text, encoding="utf-8")
                ini_results.append(resolve_db_path(argparse.Namespace(db=None, config=str(ini_file))))
            ini_file.write_text("[paths]\ndata_home: SomeOther\n", encoding="utf-8")
            colon_only_db = resolve_db_path(argparse.Namespace(db=None, config=str(ini_file)))
        finally:
            if saved_env_db is not None:
                os.environ["FOCUSFLOW_HANZI_DB"] = saved_env_db
        ok(
            "monitor reads data_home with the same INI rules as core parse_ini",
            all(p == expected_ini_db for p in ini_results) and colon_only_db == ini_dir / "data" / DB_FILE,
            ([str(p) for p in ini_results], str(colon_only_db)),
        )
        # 报告渲染抛异常时，兜底分支不能再引用 render_report 的局部变量 title 而崩掉，
        # 必须仍写出 summary.json、兜底 report.md 与 stop 事件。
        render_db = td_path / "render_fail.db"
        c = sqlite3.connect(render_db)
        c.execute("CREATE TABLE hanzi_counts (day TEXT NOT NULL, hour INTEGER NOT NULL, app TEXT NOT NULL, count INTEGER NOT NULL CHECK (count > 0), PRIMARY KEY (day, hour, app)) WITHOUT ROWID")
        c.execute("INSERT INTO hanzi_counts VALUES (?,?,?,?)", (day, 1, "a.exe", 3))
        c.commit()
        c.close()
        render_out = td_path / "session_render_fail"
        render_mon = Monitor(ns, DBReader(render_db), render_out, exe=None)
        render_mon.observe()
        orig_render = globals()["render_report"]

        def fail_render(_summary: dict[str, Any]) -> str:
            raise RuntimeError("渲染故意失败")

        globals()["render_report"] = fail_render
        try:
            render_mon.finalize("stopped")
        finally:
            globals()["render_report"] = orig_render
        fallback_report = (render_out / "report.md").read_text(encoding="utf-8") if (render_out / "report.md").is_file() else ""
        ok(
            "render_report failure still writes summary.json, fallback report and stop event",
            (render_out / "summary.json").is_file()
            and "# 汉字统计日常监测报告 — self-test" in fallback_report
            and "报告渲染失败" in fallback_report
            and "RuntimeError" in fallback_report
            and '"kind":"stop"' in (render_out / "events.jsonl").read_text(encoding="utf-8"),
            (fallback_report[:160], (render_out / "summary.json").is_file()),
        )
        # --once 是诊断命令：quick_check 不是 ok 时不能报 ok=true 并退 0（哪怕部分行读得出来）。
        # 收尾把当前前台时长补进汇总，但不能改掉「这个前台从何时开始」：
        # status.json 的 foreground.since 在 stopped 状态仍应是切到该应用的时刻。
        fg_out = td_path / "session_fg_since"
        fg_mon = Monitor(ns, DBReader(render_db), fg_out, exe=None)
        fg_mon.fg_app = "probe.exe"
        fg_mon.fg_since_mono = time.monotonic() - 10.0
        expected_since = time.time() - 10.0
        fg_mon.finalize("stopped")
        fg_status = json.loads((fg_out / "status.json").read_text(encoding="utf-8"))
        fg_summary = json.loads((fg_out / "summary.json").read_text(encoding="utf-8"))
        since_text = (fg_status.get("foreground") or {}).get("since")
        since_epoch = datetime.fromisoformat(since_text).timestamp() if isinstance(since_text, str) else None
        probe_secs = next((f["seconds"] for f in fg_summary.get("foreground_seconds", []) if f.get("app") == "probe.exe"), 0)
        ok(
            "stopped status keeps foreground.since while final duration is still accounted",
            since_epoch is not None and abs(since_epoch - expected_since) <= 2.0 and 9.0 <= probe_secs <= 12.0,
            (since_text, probe_secs),
        )
        # 可执行文件哈希：A → B 告警；换回 A 后再换成 B 是新的变更，必须再次告警。
        hash_exe = td_path / "FakeFocusFlow.exe"
        hash_exe.write_bytes(b"version-A")
        hmon = Monitor(ns, DBReader(render_db), td_path / "session_hash", exe=hash_exe)
        hmon.check_exe_hash(force=True)
        hash_exe.write_bytes(b"version-B")
        hmon.check_exe_hash(force=True)
        hash_exe.write_bytes(b"version-A")
        hmon.check_exe_hash(force=True)
        hash_exe.write_bytes(b"version-B")
        hmon.check_exe_hash(force=True)
        hash_kinds = [a["kind"] for a in hmon.alerts]
        hash_current = hmon.exe_hash_current
        hmon.events_file.close()
        ok(
            "exe hash alerts again after returning to original and changing once more",
            hash_kinds.count("exe_hash_changed") == 2 and hash_current == file_sha256(hash_exe),
            hash_kinds,
        )
        # exe 暂时读不到只报一次；恢复读取后再读不到，是新的故障，必须再报。
        missing_exe = td_path / "TemporarilyMissing.exe"
        miss_out = td_path / "session_hash_missing"
        mmon = Monitor(ns, DBReader(render_db), miss_out, exe=missing_exe)
        mmon.check_exe_hash(force=True)  # 读不到 → warning
        missing_exe.write_bytes(b"found")
        mmon.check_exe_hash(force=True)  # 恢复 → 建立起始哈希并清掉去重键
        missing_exe.unlink()
        mmon.check_exe_hash(force=True)  # 再次读不到 → 应再次 warning
        miss_kinds = [a["kind"] for a in mmon.alerts]
        mmon.events_file.close()
        ok(
            "exe hash unreadable alerts again after a successful read",
            miss_kinds.count("exe_hash_unreadable") == 2,
            miss_kinds,
        )
        # 进程枚举偶发失败时保留上一份成功快照：前台应用名不能退化成 pid:222 再变回来。
        orig_list_processes = globals()["list_processes"]
        orig_foreground_pid = globals()["foreground_pid"]
        enum_out = td_path / "session_enum_flaky"
        try:
            globals()["list_processes"] = lambda: {111: "FocusFlow.exe", 222: "probe.exe"}
            globals()["foreground_pid"] = lambda: 222
            emon = Monitor(ns, DBReader(render_db), enum_out, exe=None)
            emon.observe()
            globals()["list_processes"] = lambda: None
            emon.observe()
            globals()["list_processes"] = lambda: {111: "FocusFlow.exe", 222: "probe.exe"}
            emon.observe()
        finally:
            globals()["list_processes"] = orig_list_processes
            globals()["foreground_pid"] = orig_foreground_pid
        enum_fg_changes = emon.fg_changes
        enum_fg_app = emon.fg_app
        enum_fg_durations = dict(emon.fg_durations)
        emon.events_file.close()
        ok(
            "transient process enumeration failure keeps last foreground app label",
            enum_fg_changes == 0 and enum_fg_app == "probe.exe" and "pid:222" not in enum_fg_durations,
            (enum_fg_changes, enum_fg_app, enum_fg_durations),
        )
        import contextlib
        import io

        good_buf = io.StringIO()
        with contextlib.redirect_stdout(good_buf):
            good_rc = cmd_once(argparse.Namespace(db=str(render_db), exe=None, config=None))
        good_payload = json.loads(good_buf.getvalue())
        orig_quick = DBReader.quick_check
        DBReader.quick_check = lambda self: "*** in database main ***"
        bad_buf = io.StringIO()
        try:
            with contextlib.redirect_stdout(bad_buf):
                bad_rc = cmd_once(argparse.Namespace(db=str(render_db), exe=None, config=None))
        finally:
            DBReader.quick_check = orig_quick
        bad_payload = json.loads(bad_buf.getvalue())
        ok(
            "--once is not ok / exits non-zero when quick_check is not ok",
            good_rc == 0
            and good_payload.get("ok") is True
            and bad_rc == 1
            and bad_payload.get("ok") is False
            and bad_payload.get("db", {}).get("rows") == 1
            and "完整性" in bad_payload.get("error", ""),
            (good_rc, good_payload.get("ok"), bad_rc, bad_payload.get("ok"), bad_payload.get("error")),
        )
        # 进程枚举失败时 --once 也不能报 ok / 退 0：前台应用这一格并没有测成。
        orig_once_list = globals()["list_processes"]
        try:
            globals()["list_processes"] = lambda: None
            enum_buf = io.StringIO()
            with contextlib.redirect_stdout(enum_buf):
                enum_rc = cmd_once(argparse.Namespace(db=str(render_db), exe=None, config=None))
        finally:
            globals()["list_processes"] = orig_once_list
        enum_payload = json.loads(enum_buf.getvalue())
        ok(
            "--once reports non-ok when process enumeration fails",
            enum_rc == 1
            and enum_payload.get("ok") is False
            and enum_payload.get("process", {}).get("enumeration_ok") is False
            and "进程枚举失败" in enum_payload.get("error", ""),
            (enum_rc, enum_payload.get("ok"), enum_payload.get("error")),
        )
        # 指定了存在但读不了的 exe：--once 不能静默输出 exe_sha256=null 仍报 ok。
        orig_hash_fn = globals()["file_sha256"]

        def fail_hash(_path: Path) -> str:
            raise PermissionError("locked")

        globals()["file_sha256"] = fail_hash
        try:
            hash_buf = io.StringIO()
            with contextlib.redirect_stdout(hash_buf):
                hash_rc = cmd_once(argparse.Namespace(db=str(render_db), exe=str(hash_exe), config=None))
        finally:
            globals()["file_sha256"] = orig_hash_fn
        hash_payload = json.loads(hash_buf.getvalue())
        ok(
            "--once reports non-ok when watched exe hash cannot be read",
            hash_rc == 1
            and hash_payload.get("ok") is False
            and "PermissionError" in str(hash_payload.get("process", {}).get("exe_sha256_error"))
            and "哈希" in hash_payload.get("error", ""),
            (hash_rc, hash_payload.get("ok"), hash_payload.get("error")),
        )
        # 观察期间系统时钟被回拨：最终 duration_sec 仍须按单调时钟为正，不能出现负数。
        clock_out = td_path / "session_clock_rollback"
        clock_mon = Monitor(ns, DBReader(render_db), clock_out, exe=None)
        clock_mon.started_mono = time.monotonic() - 10.0
        clock_mon.started_epoch = time.time() + 100.0
        clock_mon.finalize("stopped")
        clock_summary = json.loads((clock_out / "summary.json").read_text(encoding="utf-8"))
        clock_duration = clock_summary["duration_sec"]
        ok(
            "final duration uses monotonic clock when wall clock rolls backward",
            9.0 <= clock_duration <= 12.0,
            (clock_duration, clock_summary.get("started_at"), clock_summary.get("ended_at")),
        )
        # 同一前台进程开始时只能查到 pid、下一拍才有 exe 名：这是补标签，不是切换应用。
        orig_rn_list = globals()["list_processes"]
        orig_rn_fg = globals()["foreground_pid"]
        rn_out = td_path / "session_fg_rename"
        try:
            globals()["list_processes"] = lambda: {}
            globals()["foreground_pid"] = lambda: 333
            rn_mon = Monitor(ns, DBReader(render_db), rn_out, exe=None)
            rn_mon.observe()
            globals()["list_processes"] = lambda: {333: "probe.exe"}
            rn_mon.observe()
        finally:
            globals()["list_processes"] = orig_rn_list
            globals()["foreground_pid"] = orig_rn_fg
        rn_app = rn_mon.fg_app
        rn_changes = rn_mon.fg_changes
        rn_durations = dict(rn_mon.fg_durations)
        rn_mon.events_file.close()
        ok(
            "pid placeholder resolving to exe name is not counted as an app switch",
            rn_app == "probe.exe" and rn_changes == 0 and "pid:333" not in rn_durations,
            (rn_app, rn_changes, rn_durations),
        )
        # 报告里的应用占比显示合计必须是 100.0%，不能因逐行四舍五入变成 100.2%。
        pct_summary = json.loads(json.dumps(clock_summary))
        pct_summary["delta_by_app"] = {f"app{i}.exe": 1 for i in range(6)}
        pct_summary["observed_increment"] = 6
        pct_report = render_report(pct_summary)
        pct_vals = [float(line.split("|")[3].strip().rstrip("%")) for line in pct_report.splitlines() if line.startswith("| app")]
        ok(
            "report application percentages sum to exactly 100.0% after rounding",
            len(pct_vals) == 6 and round(sum(pct_vals), 1) == 100.0 and pct_vals == _percents([1, 1, 1, 1, 1, 1], 6),
            pct_vals,
        )
        # 上次写标记留下的半行（无换行）不能吞掉下一条合法标记。
        mark_dir = td_path / "session_mark_partial"
        mark_dir.mkdir()
        (mark_dir / "marks.jsonl").write_bytes(b'{"ts": 1, "mark": "partial')
        mark_buf = io.StringIO()
        with contextlib.redirect_stdout(mark_buf):
            mark_rc = cmd_mark("after crash", str(mark_dir))
        mark_lines = (mark_dir / "marks.jsonl").read_text(encoding="utf-8").splitlines()
        second_mark = json.loads(mark_lines[1]) if len(mark_lines) >= 2 else {}
        ok(
            "new mark is written on a fresh line after a partial trailing line",
            mark_rc == 0 and len(mark_lines) == 2 and second_mark.get("mark") == "after crash",
            (mark_rc, mark_lines),
        )
        # 标记文件被截短/删除后从头再读：旧快照要先清掉，不能重复或残留已删标记。
        trunc_out = td_path / "session_mark_truncate"
        trunc_out.mkdir()
        trunc_file = trunc_out / "marks.jsonl"
        base_ts = time.time() - 100.0
        two_lines = [
            json.dumps({"ts": base_ts, "iso": iso_from_epoch(base_ts), "mark": "first"}, ensure_ascii=False),
            json.dumps({"ts": base_ts + 1.0, "iso": iso_from_epoch(base_ts + 1.0), "mark": "second"}, ensure_ascii=False),
        ]
        trunc_file.write_text("\n".join(two_lines) + "\n", encoding="utf-8")
        trunc_mon = Monitor(ns, DBReader(render_db), trunc_out, exe=None)
        trunc_mon.process_marks()
        trunc_after_both = [m["mark"] for m in trunc_mon.marks]
        trunc_file.write_text(two_lines[0] + "\n", encoding="utf-8")
        trunc_mon.process_marks()
        trunc_after_short = [m["mark"] for m in trunc_mon.marks]
        trunc_file.unlink()
        trunc_mon.process_marks()
        trunc_after_delete = [m["mark"] for m in trunc_mon.marks]
        trunc_mon.events_file.close()
        ok(
            "truncated or deleted marks file replaces old snapshot without duplicates",
            trunc_after_both == ["first", "second"]
            and trunc_after_short == ["first"]
            and trunc_after_delete == [],
            (trunc_after_both, trunc_after_short, trunc_after_delete),
        )
        # 损坏的极大 ts（无 iso）不能把 process_marks 抛崩；应留一条 mark_invalid 并继续读后面的标记。
        bad_ts_out = td_path / "session_mark_bad_ts"
        bad_ts_out.mkdir()
        good_ts = time.time()
        (bad_ts_out / "marks.jsonl").write_text(
            "\n".join([
                json.dumps({"ts": 1e30, "mark": "future"}),
                json.dumps({"ts": good_ts, "iso": iso_from_epoch(good_ts), "mark": "good"}),
            ]) + "\n",
            encoding="utf-8",
        )
        bmon = Monitor(ns, DBReader(render_db), bad_ts_out, exe=None)
        bmon.process_marks()
        bmon_marks = [m["mark"] for m in bmon.marks]
        bmon.events_file.close()
        bad_evs = []
        for raw_line in (bad_ts_out / "events.jsonl").read_text(encoding="utf-8").splitlines():
            try:
                event = json.loads(raw_line)
            except json.JSONDecodeError:
                continue
            if event.get("kind") == "mark_invalid":
                bad_evs.append(str(event.get("error", "")))
        ok(
            "unrepresentable mark timestamp is skipped with mark_invalid and later marks load",
            bmon_marks == ["good"] and len(bad_evs) == 1 and bad_evs[0].startswith("bad timestamp:"),
            (bmon_marks, bad_evs),
        )
        # Markdown 单元格必须先转义反斜杠再转义竖线，并去掉 CR/LF。
        bs = chr(92)
        raw_md = "C:" + bs + "tmp | a" + bs + "|b\r\nnext"
        escaped_md = _md_escape(raw_md)
        expected_md = "C:" + bs * 2 + "tmp " + bs + "| a" + bs * 3 + "|b next"
        ok(
            "markdown cell escaping doubles backslashes before escaping pipes and strips CRLF",
            escaped_md == expected_md,
            (escaped_md, expected_md),
        )
        # 实时监测：进程枚举坏掉应发一次提示告警并在 status 里标 enumeration_ok=false，恢复后重置。
        orig_pe_list = globals()["list_processes"]
        orig_pe_fg = globals()["foreground_pid"]
        orig_pe_path = globals()["process_image_path"]
        pe_out = td_path / "session_enum_alert"
        try:
            globals()["list_processes"] = lambda: {111: hash_exe.name}
            globals()["foreground_pid"] = lambda: 111
            globals()["process_image_path"] = lambda _pid: str(hash_exe)
            pmon = Monitor(ns, DBReader(render_db), pe_out, exe=hash_exe)
            pmon.poll_processes(time.monotonic())
            enum_ok_before = pmon.process_enum_ok
            globals()["list_processes"] = lambda: None
            pmon.poll_processes(time.monotonic())
            enum_bad = pmon.status_payload("running")["process"].get("enumeration_ok")
            pmon.poll_processes(time.monotonic())  # 同一故障期不重复告警
            globals()["list_processes"] = lambda: {111: hash_exe.name}
            pmon.poll_processes(time.monotonic())
            enum_ok_after = pmon.process_enum_ok
            enum_kinds = [a["kind"] for a in pmon.alerts]
            enum_failures = pmon.process_enum_failures
        finally:
            globals()["list_processes"] = orig_pe_list
            globals()["foreground_pid"] = orig_pe_fg
            globals()["process_image_path"] = orig_pe_path
        pmon.events_file.close()
        ok(
            "live process enumeration failure alerts once and clears on recovery",
            enum_ok_before is True
            and enum_bad is False
            and enum_ok_after is True
            and enum_kinds.count("process_enum_failed") == 1
            and enum_failures == 1,
            (enum_ok_before, enum_bad, enum_ok_after, enum_kinds, enum_failures),
        )
        # 延迟采样的大额增量不能进滚动窗口；否则下一拍正常采样会用它凑满阈值触发 burst_rate。
        burst_ns = argparse.Namespace(**{**vars(ns), "burst_limit": 180, "stop_on_alert": False})
        burst_out = td_path / "session_delayed_burst"
        burst_mon = Monitor(burst_ns, DBReader(render_db), burst_out, exe=None)
        dkey = ("2026-12-20", 1, "a.exe")
        t0_epoch = time.time() - 30.0
        t0_mono = time.monotonic() - 30.0
        burst_mon._handle_db_success({dkey: 10}, t0_epoch, t0_mono)
        burst_mon._handle_db_success({dkey: 210}, t0_epoch + 20.0, t0_mono + 20.0)  # 延迟 +200
        burst_mon._handle_db_success({dkey: 211}, t0_epoch + 21.0, t0_mono + 21.0)  # 正常 +1
        burst_kinds = [a["kind"] for a in burst_mon.alerts]
        burst_delayed = burst_mon.delayed_increment
        burst_mon.events_file.close()
        ok(
            "delayed poll increments do not feed the burst-rate rolling window",
            burst_delayed == 200 and "burst_rate" not in burst_kinds and "large_delta" not in burst_kinds,
            (burst_delayed, burst_kinds),
        )
        # 系统时钟被回拨：滚动窗口与 30 秒告警去重必须按单调时钟算。按墙钟 epoch 时，
        # 15 秒（单调时间）前的 100 字会被当成 10 秒内，与新的 80 字凑成 180 误报 burst_rate。
        # poll-ms=5000 时延迟阈值是 15 秒：三拍间隔 2s/14s 都算正常采样，
        # 而 1002 那一拍的增量到 1016 拍已经超出 10 秒滚动窗口，必须过期。
        roll_ns = argparse.Namespace(**{**vars(ns), "poll_ms": 5000, "burst_limit": 180, "stop_on_alert": False})
        roll_mon = Monitor(roll_ns, DBReader(render_db), td_path / "session_clock_rollback_burst", exe=None)
        roll_mon._handle_db_success({dkey: 10}, 1_700_000_000.0, 1000.0)
        roll_mon._handle_db_success({dkey: 110}, 1_700_000_002.0, 1002.0)  # 正常 +100
        roll_mon._handle_db_success({dkey: 190}, 1_699_999_990.0, 1016.0)  # 墙钟回拨 30s；单调时间已过 14s
        roll_kinds_after_rollback = [a["kind"] for a in roll_mon.alerts]
        roll_mon.events_file.close()
        # 再验告警去重冷却：第一次 burst_rate 后墙钟回拨 25s、单调时间过 31s，应能再次告警。
        cool_ns = argparse.Namespace(**{**vars(ns), "poll_ms": 20000, "burst_limit": 180, "stop_on_alert": False})
        cool_mon = Monitor(cool_ns, DBReader(render_db), td_path / "session_clock_rollback_cooldown", exe=None)
        cool_mon._handle_db_success({dkey: 10}, 1_700_000_000.0, 2000.0)
        cool_mon._handle_db_success({dkey: 200}, 1_700_000_005.0, 2005.0)  # 触发 burst_rate #1
        cool_mon._handle_db_success({dkey: 390}, 1_699_999_980.0, 2036.0)  # 墙钟回拨 25s，单调时间 +31s（阈值 60s 内算正常拍）
        cool_bursts = [a["kind"] for a in cool_mon.alerts].count("burst_rate")
        cool_mon.events_file.close()
        ok(
            "burst-rate rolling window and cooldown use monotonic clock across wall-clock rollback",
            "burst_rate" not in roll_kinds_after_rollback and cool_bursts == 2,
            (roll_kinds_after_rollback, cool_bursts),
        )
        # 延迟补读的增量同样不能进连续输入段，避免把 20 秒积压写成 1 秒连续输入。
        burst2_mon = Monitor(burst_ns, DBReader(render_db), td_path / "session_delayed_burst2", exe=None)
        burst2_mon._handle_db_success({dkey: 10}, t0_epoch, t0_mono)
        burst2_mon._handle_db_success({dkey: 210}, t0_epoch + 20.0, t0_mono + 20.0)
        burst2_mon._handle_db_success({dkey: 211}, t0_epoch + 21.0, t0_mono + 21.0)
        burst_totals = [b["total"] for b in burst2_mon.bursts.bursts]
        burst2_mon.events_file.close()
        ok(
            "delayed poll increments are not merged into continuous typing bursts",
            burst_totals == [1],
            burst_totals,
        )
        # 读库出错期间 status.json 的 db.read_ok 必须是 false，而不是仍保留上次成功快照的 true。
        dbstat_out = td_path / "session_dbread_status"
        dbstat_mon = Monitor(ns, DBReader(render_db), dbstat_out, exe=None)
        dbstat_rows = DBReader(render_db).read_rows()
        dbstat_mon._handle_db_success(dbstat_rows, time.time(), time.monotonic())
        dbstat_mon._handle_db_error(OSError("simulated read failure"))
        read_ok_during_error = dbstat_mon.status_payload("running")["db"].get("read_ok")
        dbstat_mon._handle_db_success(dbstat_rows, time.time(), time.monotonic())
        read_ok_after_recovery = dbstat_mon.status_payload("running")["db"].get("read_ok")
        dbstat_mon.events_file.close()
        ok(
            "status db.read_ok is false during read errors and true after recovery",
            read_ok_during_error is False and read_ok_after_recovery is True,
            (read_ok_during_error, read_ok_after_recovery),
        )
        # 标记文件里有写半截的非法 UTF-8 字节不能带走观察循环：坏行跳过，后续合法标记仍读。
        bad_utf_out = td_path / "session_mark_bad_utf8"
        bad_utf_out.mkdir()
        good_utf_line = json.dumps({"ts": good_ts, "iso": iso_from_epoch(good_ts), "mark": "good"}, ensure_ascii=False).encode("utf-8") + b"\n"
        (bad_utf_out / "marks.jsonl").write_bytes(b'\xff\xfe{"bad":1\n' + good_utf_line)
        umon = Monitor(ns, DBReader(render_db), bad_utf_out, exe=None)
        umon.process_marks()
        umarks = [m["mark"] for m in umon.marks]
        umon.events_file.close()
        utf_invalid = []
        for raw_line in (bad_utf_out / "events.jsonl").read_text(encoding="utf-8").splitlines():
            try:
                event = json.loads(raw_line)
            except json.JSONDecodeError:
                continue
            if event.get("kind") == "mark_invalid":
                utf_invalid.append(str(event.get("error", "")))
        ok(
            "invalid UTF-8 in marks file is skipped without crashing and later marks load",
            umarks == ["good"] and any("JSONDecodeError" in e for e in utf_invalid),
            (umarks, utf_invalid),
        )
        # 标记文本里带 Unicode 行分隔符（U+2028/U+2029/U+0085）时 json.dumps 不转义它们；
        # 旧代码用 str.splitlines() 会把一条记录切成两段坏 JSON，整条标记丢失。
        sep_out = td_path / "session_mark_unicode_separators"
        sep_marks = ["前\u2028后", "前\u2029后", "前\u0085后", "emoji 🚀 正常"]
        with contextlib.redirect_stdout(io.StringIO()):
            sep_rcs = [cmd_mark(t, str(sep_out)) for t in sep_marks]
        smon = Monitor(ns, DBReader(render_db), sep_out, exe=None)
        smon.process_marks()
        smon.process_marks()  # 第二拍不能重复读入
        loaded_sep_marks = [m["mark"] for m in smon.marks]
        smon.events_file.close()
        sep_invalid = []
        for raw_line in (sep_out / "events.jsonl").read_text(encoding="utf-8").split("\n"):
            if not raw_line:
                continue
            event = json.loads(raw_line)
            if event.get("kind") == "mark_invalid":
                sep_invalid.append(event)
        ok(
            "marks containing Unicode line separators load intact and are not split into bad JSON",
            sep_rcs == [0, 0, 0, 0]
            and loaded_sep_marks == sep_marks
            and sep_invalid == [],
            (sep_rcs, loaded_sep_marks, len(sep_invalid)),
        )
        # 标记文件暂时读不到时只记一次事件；恢复成功后再坏，应再次留痕。
        err_out = td_path / "session_mark_read_err"
        err_out.mkdir()
        err_marks = err_out / "marks.jsonl"
        err_marks.mkdir()  # 同名目录：读它触发 OSError，不依赖文件锁
        emon2 = Monitor(ns, DBReader(render_db), err_out, exe=None)
        emon2.process_marks()
        err_marks.rmdir()
        err_marks.write_text(json.dumps({"ts": good_ts, "iso": iso_from_epoch(good_ts), "mark": "ok"}, ensure_ascii=False) + "\n", encoding="utf-8")
        emon2.process_marks()
        err_marks.unlink()
        err_marks.mkdir()
        emon2.process_marks()
        emon2.events_file.close()
        mark_read_errors = []
        for raw_line in (err_out / "events.jsonl").read_text(encoding="utf-8").splitlines():
            try:
                event = json.loads(raw_line)
            except json.JSONDecodeError:
                continue
            if event.get("kind") == "mark_read_error":
                mark_read_errors.append(event)
        ok(
            "mark read error event is emitted again after a successful read in between",
            len(mark_read_errors) == 2,
            len(mark_read_errors),
        )
        # --exe 指向不存在的路径时是诊断失败，不能因为同名进程恰好存在就报 ok=true / 退 0。
        orig_miss_list = globals()["list_processes"]
        orig_miss_fg = globals()["foreground_pid"]
        orig_miss_path = globals()["process_image_path"]
        missing_watched = td_path / "MissingFocusFlow.exe"
        try:
            globals()["list_processes"] = lambda: {999: missing_watched.name}
            globals()["foreground_pid"] = lambda: 999
            globals()["process_image_path"] = lambda _pid: None
            miss_buf = io.StringIO()
            with contextlib.redirect_stdout(miss_buf):
                miss_rc = cmd_once(argparse.Namespace(db=str(render_db), exe=str(missing_watched), config=None))
        finally:
            globals()["list_processes"] = orig_miss_list
            globals()["foreground_pid"] = orig_miss_fg
            globals()["process_image_path"] = orig_miss_path
        miss_payload = json.loads(miss_buf.getvalue())
        ok(
            "--once reports non-ok when watched exe path does not exist",
            miss_rc == 1
            and miss_payload.get("ok") is False
            and miss_payload.get("process", {}).get("exe_exists") is False
            and "不存在" in miss_payload.get("error", ""),
            (miss_rc, miss_payload.get("ok"), miss_payload.get("error")),
        )
        # 进程消失后同一 pid 可能被复用：路径不符告警去重键要随 pid 退出清掉。
        orig_pm_list = globals()["list_processes"]
        orig_pm_fg = globals()["foreground_pid"]
        orig_pm_path = globals()["process_image_path"]
        pmis_out = td_path / "session_pid_path_mismatch"
        try:
            globals()["foreground_pid"] = lambda: 111
            globals()["process_image_path"] = lambda _pid: str(td_path / "Other" / hash_exe.name)
            globals()["list_processes"] = lambda: {111: hash_exe.name}
            pmis = Monitor(ns, DBReader(render_db), pmis_out, exe=hash_exe)
            pmis.poll_processes(time.monotonic())
            globals()["list_processes"] = lambda: {}
            pmis.poll_processes(time.monotonic())
            globals()["list_processes"] = lambda: {111: hash_exe.name}
            pmis.poll_processes(time.monotonic())
            pmis_kinds = [a["kind"] for a in pmis.alerts]
        finally:
            globals()["list_processes"] = orig_pm_list
            globals()["foreground_pid"] = orig_pm_fg
            globals()["process_image_path"] = orig_pm_path
        pmis.events_file.close()
        ok(
            "process path mismatch alerts again after pid exit and reuse",
            pmis_kinds.count("process_path_mismatch") == 2,
            pmis_kinds,
        )
        # Toolhelp 遍历中途失败（非 ERROR_NO_MORE_FILES）必须判为枚举失败，不能交回半张表。
        if IS_WINDOWS:
            orig_next_proc = _k32.Process32NextW  # type: ignore[name-defined]

            def abort_next_w(_snap: Any, _entry: Any) -> int:
                ctypes.set_last_error(5)
                return 0

            ctypes.set_last_error(0)
            _k32.Process32NextW = abort_next_w  # type: ignore[name-defined]
            try:
                partial_processes = list_processes()
            finally:
                _k32.Process32NextW = orig_next_proc  # type: ignore[name-defined]
            ok(
                "truncated process enumeration returns failure rather than a partial map",
                partial_processes is None
                and _toolhelp_next_is_end(WIN_ERROR_NO_MORE_FILES)
                and not _toolhelp_next_is_end(5),
                partial_processes if partial_processes is None else len(partial_processes),
            )
        else:
            ok("truncated process enumeration returns failure rather than a partial map", True)
        # 未指定 --exe 的默认观察也必须跟踪进程枚举失败/恢复，不能静默沿用旧快照。
        orig_ne_list = globals()["list_processes"]
        orig_ne_fg = globals()["foreground_pid"]
        try:
            globals()["list_processes"] = lambda: None
            globals()["foreground_pid"] = lambda: 0
            noexe = Monitor(ns, DBReader(render_db), td_path / "session_noexe_enum", exe=None)
            noexe.observe()
            ne_bad = noexe.process_enum_ok
            ne_status_bad = noexe.status_payload("running")["process"].get("enumeration_ok")
            globals()["list_processes"] = lambda: {7: "x.exe"}
            noexe.observe()
            ne_ok = noexe.process_enum_ok
            ne_status_ok = noexe.status_payload("running")["process"].get("enumeration_ok")
            ne_kinds = [a["kind"] for a in noexe.alerts]
            ne_failures = noexe.process_enum_failures
        finally:
            globals()["list_processes"] = orig_ne_list
            globals()["foreground_pid"] = orig_ne_fg
        noexe.events_file.close()
        ne_recovered = False
        for raw_line in (noexe.out_dir / "events.jsonl").read_text(encoding="utf-8").splitlines():
            try:
                event = json.loads(raw_line)
            except json.JSONDecodeError:
                continue
            if event.get("kind") == "process_enum_recovered":
                ne_recovered = True
        ok(
            "exe-less live monitor tracks process enumeration failure and recovery",
            ne_bad is False
            and ne_status_bad is False
            and ne_ok is True
            and ne_status_ok is True
            and ne_failures == 1
            and ne_kinds.count("process_enum_failed") == 1
            and ne_recovered,
            (ne_bad, ne_status_bad, ne_ok, ne_status_ok, ne_failures, ne_kinds, ne_recovered),
        )
        # 收尾 quick_check 直接抛异常也要像返回坏结果一样记 critical 告警，不能只写 error 字符串。
        finmon = Monitor(ns, DBReader(render_db), td_path / "session_final_integrity_err", exe=None)
        finmon.observe()

        def boom_quick_check() -> str:
            raise RuntimeError("boom")

        finmon.db.quick_check = boom_quick_check  # type: ignore[method-assign]
        finmon.finalize("stopped")
        final_integrity_alerts = [
            a for a in finmon.alerts
            if a["kind"] == "integrity_failed" and a.get("details", {}).get("phase") == "final"
        ]
        final_summary = json.loads((finmon.out_dir / "summary.json").read_text(encoding="utf-8"))
        ok(
            "final integrity check exception raises integrity_failed alert like a bad result",
            len(final_integrity_alerts) == 1
            and final_integrity_alerts[0]["severity"] == "critical"
            and str(final_summary.get("integrity_final", "")).startswith("error: boom"),
            (final_integrity_alerts, final_summary.get("integrity_final")),
        )
        # 哈希读不到时 status.process.exe_hash_ok=false（不把上一次旧摘要当当前实测），恢复后 true。
        orig_fsha = globals()["file_sha256"]
        hm = Monitor(ns, DBReader(render_db), td_path / "session_exe_hash_health", exe=hash_exe)
        hm.check_exe_hash(force=True)
        hash_ok_before = hm.status_payload("running")["process"].get("exe_hash_ok")

        def locked_sha(_p: Any) -> str:
            raise OSError("locked")

        globals()["file_sha256"] = locked_sha
        try:
            hm.check_exe_hash(force=True)
            hash_ok_during = hm.status_payload("running")["process"].get("exe_hash_ok")
            hash_kinds = [a["kind"] for a in hm.alerts]
        finally:
            globals()["file_sha256"] = orig_fsha
        hm.check_exe_hash(force=True)
        hash_ok_after = hm.status_payload("running")["process"].get("exe_hash_ok")
        hm.events_file.close()
        ok(
            "status process.exe_hash_ok is false while exe hash unreadable and true after recovery",
            hash_ok_before is True
            and hash_ok_during is False
            and hash_ok_after is True
            and hash_kinds.count("exe_hash_unreadable") == 1,
            (hash_ok_before, hash_ok_during, hash_ok_after, hash_kinds),
        )
        # 收尾最终完整性结论必须写进最终 status.json 的 db.integrity_last，不能停留在周期 ok。
        stmon = Monitor(ns, DBReader(render_db), td_path / "session_final_integrity_status", exe=None)
        stmon.observe()
        stmon.db.quick_check = lambda: "*** bad db ***"  # type: ignore[method-assign]
        stmon.finalize("stopped")
        st_status = json.loads((stmon.out_dir / "status.json").read_text(encoding="utf-8"))
        st_summary = json.loads((stmon.out_dir / "summary.json").read_text(encoding="utf-8"))
        ok(
            "final integrity result is reflected in final status.json db.integrity_last",
            st_status.get("state") == "stopped"
            and st_status.get("db", {}).get("integrity_last") == "*** bad db ***"
            and st_summary.get("integrity_final") == "*** bad db ***",
            (st_status.get("db", {}).get("integrity_last"), st_summary.get("integrity_final")),
        )
        # --repair-session 补齐的停止状态应沿用 summary 最终完整性/告警/时长，而非上次周期旧值。
        rep_out = td_path / "session_repair_status"
        repmon = Monitor(ns, DBReader(render_db), rep_out, exe=None)
        repmon.observe()
        repmon.db.quick_check = lambda: "*** bad repaired db ***"  # type: ignore[method-assign]
        repmon.finalize("stopped")
        summary_before = json.loads((rep_out / "summary.json").read_text(encoding="utf-8"))
        # 模拟收尾中断：最终 status 没写成，只剩周期 running 旧状态。
        stale_status = repmon.status_payload("running")
        stale_status["state"] = "running"
        stale_status["db"] = dict(stale_status.get("db", {}))
        stale_status["db"]["integrity_last"] = "ok"
        write_json_atomic(rep_out / "status.json", stale_status)
        rep_buf = io.StringIO()
        with contextlib.redirect_stdout(rep_buf):
            rep_rc = cmd_repair_session(str(rep_out))
        repaired_status = json.loads((rep_out / "status.json").read_text(encoding="utf-8"))
        ok(
            "repaired session status syncs final integrity alerts and elapsed time from summary",
            rep_rc == 0
            and repaired_status.get("state") == "stopped"
            and repaired_status.get("db", {}).get("integrity_last") == "*** bad repaired db ***"
            and repaired_status.get("elapsed_sec") == summary_before.get("duration_sec")
            and repaired_status.get("alert_counts", {}).get("total") == len(summary_before.get("alerts", [])),
            (
                rep_rc,
                repaired_status.get("db", {}).get("integrity_last"),
                repaired_status.get("elapsed_sec"),
                summary_before.get("duration_sec"),
                repaired_status.get("alert_counts"),
            ),
        )
        # --out-dir / --mark --session-dir 指向已有普通文件时给干净错误并退 2，不再抛 traceback。
        not_dir = td_path / "not_a_directory.txt"
        not_dir.write_text("占用", encoding="utf-8")
        err_buf = io.StringIO()
        with contextlib.redirect_stderr(err_buf):
            mark_file_rc = cmd_mark("m", str(not_dir))
        with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
            main_file_rc = main(["--out-dir", str(not_dir), "--db", str(render_db)])
        ok(
            "file path used as session dir returns clean error exit 2 for monitor and mark",
            mark_file_rc == 2
            and main_file_rc == 2
            and "不是目录" in err_buf.getvalue()
            and not_dir.is_file(),
            (mark_file_rc, main_file_rc, err_buf.getvalue()),
        )
        # 会话目录本身不存在、但父路径是普通文件：mkdir 抛 FileExistsError，不能裸 traceback。
        parent_is_file = td_path / "parent_is_file.txt"
        parent_is_file.write_text("占用", encoding="utf-8")
        nested_bad = parent_is_file / "session"
        nested_mark_err = io.StringIO()
        with contextlib.redirect_stderr(nested_mark_err):
            nested_mark_rc = cmd_mark("m", str(nested_bad))
        nested_main_err = io.StringIO()
        with contextlib.redirect_stderr(nested_main_err), contextlib.redirect_stdout(io.StringIO()):
            nested_main_rc = main(["--out-dir", str(nested_bad), "--db", str(render_db)])
        ok(
            "ancestor path being a regular file returns clean error exit 2 for monitor and mark",
            nested_mark_rc == 2
            and nested_main_rc == 2
            and "无法创建" in nested_mark_err.getvalue()
            and "无法创建" in nested_main_err.getvalue()
            and parent_is_file.is_file(),
            (nested_mark_rc, nested_main_rc, nested_mark_err.getvalue(), nested_main_err.getvalue()),
        )
        # 会话目录里 marks.jsonl 被建成同名目录时，cmd_mark 给干净错误退 1 而不是抛 IsADirectoryError。
        bad_mark_dir = td_path / "session_mark_path_is_dir"
        (bad_mark_dir / "marks.jsonl").mkdir(parents=True)
        mark_err = io.StringIO()
        with contextlib.redirect_stderr(mark_err):
            mark_dir_rc = cmd_mark("标记", str(bad_mark_dir))
        ok(
            "cmd_mark reports clean error when marks.jsonl path is a directory",
            mark_dir_rc == 1
            and "写标记失败" in mark_err.getvalue()
            and (bad_mark_dir / "marks.jsonl").is_dir(),
            (mark_dir_rc, mark_err.getvalue()),
        )
        # 重定向 stdout 到管道/文件时 Windows 默认按 ANSI 代码页（如 GBK）编码：含 emoji 的
        # 标记原先已写入 marks.jsonl，却在 print 时抛 UnicodeEncodeError 以 traceback 退 1。
        # 子进程强制 PYTHONIOENCODING=gbk 复现，要求 main 先把 stdio 统一成 UTF-8。
        gbk_out = td_path / "session_gbk_mark"
        gbk_env = dict(os.environ, PYTHONIOENCODING="gbk", PYTHONDONTWRITEBYTECODE="1")
        gbk_proc = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()), "--mark", "emoji 🚀 标记", "--session-dir", str(gbk_out)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=gbk_env,
            timeout=60,
        )
        gbk_records = [
            json.loads(line)
            for line in (gbk_out / "marks.jsonl").read_text(encoding="utf-8").split("\n")
            if line
        ]
        ok(
            "mark command survives a GBK stdout pipe with emoji text (stdio is UTF-8)",
            gbk_proc.returncode == 0
            and b"Traceback" not in gbk_proc.stderr
            and [r.get("mark") for r in gbk_records] == ["emoji 🚀 标记"],
            (gbk_proc.returncode, gbk_proc.stderr[-200:]),
        )
        # --repair-session 遇到 events.jsonl 是同名目录：在改写 report/status 前报错退 1，不抛 traceback。
        repair_ev_out = td_path / "session_repair_events_dir"
        rmon_ev = Monitor(ns, DBReader(render_db), repair_ev_out, exe=None)
        rmon_ev.observe()
        rmon_ev.finalize("stopped")
        status_before_bytes = (repair_ev_out / "status.json").read_bytes()
        repair_ev = repair_ev_out / "events.jsonl"
        repair_ev.unlink()
        repair_ev.mkdir()
        repair_ev_err = io.StringIO()
        with contextlib.redirect_stderr(repair_ev_err):
            repair_ev_rc = cmd_repair_session(str(repair_ev_out))
        ok(
            "repair-session rejects events.jsonl directory before rewriting status",
            repair_ev_rc == 1
            and "events.jsonl 不是普通文件" in repair_ev_err.getvalue()
            and repair_ev.is_dir()
            and (repair_ev_out / "status.json").read_bytes() == status_before_bytes,
            (repair_ev_rc, repair_ev_err.getvalue()),
        )
    print(f"SELF_TEST_OK {checks} checks")
    return 0


def cmd_repair_session(session_dir: str) -> int:
    """从已落盘的 summary.json 补出 report.md、停止状态与 stop 事件（收尾被意外打断时用）。"""
    out = Path(session_dir)
    summary_path = out / "summary.json"
    if not summary_path.is_file():
        print(f"[HANZI-WATCH][ERROR] 找不到 {summary_path}", file=sys.stderr)
        return 1
    try:
        summary = json.loads(summary_path.read_text(encoding="utf-8"))
        report = render_report(summary)
    except Exception as exc:  # noqa: BLE001
        print(f"[HANZI-WATCH][ERROR] 读取 summary.json 或渲染报告失败：{type(exc).__name__}: {exc}", file=sys.stderr)
        return 1
    # 先确认 events.jsonl 不是目录等非普通文件，避免已改写 report/status 后才在追加 stop 事件时抛异常。
    events_path = out / "events.jsonl"
    if events_path.exists() and not events_path.is_file():
        print(f"[HANZI-WATCH][ERROR] 事件文件 events.jsonl 不是普通文件：{events_path}", file=sys.stderr)
        return 1
    tmp = out / "report.md.tmp"
    tmp.write_text(report, encoding="utf-8")
    os.replace(tmp, out / "report.md")

    status_path = out / "status.json"
    status: dict[str, Any] = {}
    if status_path.is_file():
        try:
            loaded = json.loads(status_path.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                status = loaded
        except Exception:  # noqa: BLE001
            status = {}
    status["state"] = "stopped"
    status["stop_reason"] = summary.get("stop_reason")
    status["stopped_at"] = summary.get("ended_at")
    status["updated_at"] = iso_now()
    # 修复的会话可能正好停在 finalize 写完 summary、还没写最终 status.json 的时刻；
    # 只改 state 会把上次周期写入的 integrity_last/observed_increment/告警计数留在旧值。
    if summary.get("duration_sec") is not None:
        status["elapsed_sec"] = summary.get("duration_sec")
    if summary.get("observed_increment") is not None:
        status["observed_increment"] = summary.get("observed_increment")
    db_status = status.get("db")
    if not isinstance(db_status, dict):
        db_status = {}
    summary_final = summary.get("final") if isinstance(summary.get("final"), dict) else None
    if summary_final is not None:
        for key in ("rows", "total", "today", "today_day", "by_app", "by_day", "by_hour"):
            if key in summary_final:
                db_status[key] = summary_final[key]
    if isinstance(summary.get("integrity_final"), str):
        db_status["integrity_last"] = summary["integrity_final"]
    if summary.get("observed_increment") is not None:
        db_status["observed_increment"] = summary["observed_increment"]
    if summary.get("observed_removed_total") is not None:
        db_status["observed_removed"] = summary["observed_removed_total"]
    status["db"] = db_status
    summary_alerts = summary.get("alerts") if isinstance(summary.get("alerts"), list) else []
    status["alert_counts"] = {
        "critical": summary.get("critical_count", 0),
        "warning": summary.get("warning_count", 0),
        "total": len(summary_alerts),
    }
    status["recent_alerts"] = summary_alerts[-8:]
    if summary.get("delayed_polls") is not None:
        status["delayed_polls"] = summary["delayed_polls"]
    if summary.get("delayed_increment") is not None:
        status["delayed_increment"] = summary["delayed_increment"]
    write_json_atomic(status_path, status)

    has_stop = False
    prefix_newline = False
    if events_path.is_file():
        raw = events_path.read_bytes()
        prefix_newline = bool(raw) and not raw.endswith(b"\n")
        for line in raw.decode("utf-8", errors="replace").splitlines():
            try:
                if json.loads(line).get("kind") == "stop":
                    has_stop = True
                    break
            except Exception:  # noqa: BLE001
                continue
    if not has_stop:
        rec = {
            "ts": round(time.time(), 3),
            "iso": iso_now(),
            "kind": "stop",
            "reason": summary.get("stop_reason"),
            "duration_sec": summary.get("duration_sec"),
            "observed_increment": summary.get("observed_increment"),
            "alerts": len(summary.get("alerts", [])),
            "critical": summary.get("critical_count"),
            "warning": summary.get("warning_count"),
            "accounting_holds": summary.get("accounting_holds"),
            "report": str(out / "report.md"),
            "recovered_by": "--repair-session",
        }
        with open(events_path, "a", encoding="utf-8") as f:
            if prefix_newline:
                f.write("\n")
            f.write(json.dumps(rec, ensure_ascii=False, separators=(",", ":")) + "\n")
    print(f"[HANZI-WATCH] repaired session={out} report={out / 'report.md'} state=stopped stop_reason={summary.get('stop_reason')} stop_event_added={not has_stop}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="FocusFlow 汉字统计只读日常观察器")
    p.add_argument("--db", help="focusflow_hanzi.db 路径（默认 FOCUSFLOW_HANZI_DB、配置文件 data_home 或仓库 data/）")
    p.add_argument("--config", help="用于解析 [paths] data_home 的 config.ini 路径")
    p.add_argument("--exe", help="被监视的 FocusFlow.exe 路径（用于进程/哈希核对）")
    p.add_argument("--label", default="", help="本次观察的标签，写进报告")
    p.add_argument("--out-dir", help="会话输出目录（默认 logs/hanzi-watch/<时间戳>）")
    p.add_argument("--duration-min", type=float, default=480.0, help="最长观察分钟数，0=不限（默认 480）")
    p.add_argument("--poll-ms", type=int, default=DEFAULT_POLL_MS, help="轮询间隔毫秒（默认 1000，最小 50）")
    p.add_argument("--stop-file", help="该文件出现后优雅停止并出报告")
    p.add_argument("--stop-on-alert", action="store_true", help="出现严重（critical）告警时提前结束并出报告（用于自动叫醒）")
    p.add_argument("--large-delta", type=int, default=DEFAULT_LARGE_DELTA, help=f"单次采样新增字数告警阈值（默认 {DEFAULT_LARGE_DELTA}）")
    p.add_argument("--burst-window-sec", type=float, default=DEFAULT_BURST_WINDOW_SEC, help="短时高速累计窗口秒（默认 10）")
    p.add_argument("--burst-limit", type=int, default=DEFAULT_BURST_LIMIT, help="窗口内累计新增告警阈值（默认 180）")
    p.add_argument("--idle-alert-ms", type=int, default=DEFAULT_IDLE_ALERT_MS, help="新增发生时系统空闲超过该毫秒数告警（默认 3500）")
    p.add_argument("--burst-gap-sec", type=float, default=DEFAULT_BURST_GAP_SEC, help="连续输入段合并间隔秒（默认 3）")
    p.add_argument("--hash-every-sec", type=float, default=DEFAULT_HASH_EVERY_SEC, help="可执行文件哈希复核间隔（默认 30）")
    p.add_argument("--integrity-every-sec", type=float, default=DEFAULT_INTEGRITY_EVERY_SEC, help="quick_check 周期（默认 300）")
    p.add_argument("--status-every-sec", type=float, default=DEFAULT_STATUS_EVERY_SEC, help="status.json 刷新间隔（默认 2）")
    p.add_argument("--once", action="store_true", help="只读取一次快照并打印 JSON，不落盘、不持续监测")
    p.add_argument("--mark", metavar="TEXT", help="向已有会话追加一条场景标记（配合 --session-dir）")
    p.add_argument("--session-dir", help="--mark 的会话输出目录")
    p.add_argument("--repair-session", metavar="DIR", help="从已有会话的 summary.json 补出 report.md、停止状态与 stop 事件")
    p.add_argument("--self-test", action="store_true", help="用临时夹具自检，不接触生产数据库、不持续监测")
    return p


def _configure_stdio() -> None:
    """把标准输出/错误统一成 UTF-8，避免重定向时按 ANSI 代码页编码而崩在 print 上。

    Windows 上 stdout/stderr 被重定向到文件或管道时默认用 ANSI 代码页（如 GBK）；
    --mark 的文本、路径里带 emoji / U+2028 时 print 会抛 UnicodeEncodeError —— 标记
    其实已经写进 marks.jsonl，命令却以 traceback 退 1。events/report/status 本来就是
    UTF-8，输出也统一 UTF-8（实在编不了的字符替换掉，绝不让打印打断观察）。
    控制台、StringIO 等不支持 reconfigure 的流直接跳过。
    """
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is None:
            continue
        try:
            reconfigure(encoding="utf-8", errors="replace")
        except (OSError, ValueError):
            pass


def main(argv: list[str] | None = None) -> int:
    _configure_stdio()
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.poll_ms < 50:
        parser.error("--poll-ms 最小为 50")
    if args.self_test:
        try:
            return cmd_self_test()
        except AssertionError as exc:
            print(f"SELF_TEST_FAILED {exc}", file=sys.stderr)
            return 1
    if args.mark is not None:
        if not args.session_dir:
            parser.error("--mark 需要同时给出 --session-dir")
        return cmd_mark(args.mark, args.session_dir)
    if args.repair_session:
        return cmd_repair_session(args.repair_session)
    if args.once:
        return cmd_once(args)
    db_path = resolve_db_path(args)
    exe = Path(args.exe).expanduser() if args.exe else None
    if args.out_dir:
        out_dir = Path(args.out_dir)
    else:
        out_dir = SCRIPT_REPO / "logs" / "hanzi-watch" / _local_now().strftime("%Y%m%d-%H%M%S")
    if out_dir.exists() and not out_dir.is_dir():
        print(f"[HANZI-WATCH][ERROR] 输出路径不是目录：{out_dir}；请换一个新的会话目录", file=sys.stderr)
        return 2
    try:
        out_dir.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        # 输出目录本身不存在、但父路径是普通文件时，mkdir 会抛 FileExistsError。
        print(f"[HANZI-WATCH][ERROR] 无法创建输出目录：{out_dir}（{exc}）；请换一个新的会话目录", file=sys.stderr)
        return 2
    if out_dir.exists() and (out_dir / "events.jsonl").exists():
        print(f"[HANZI-WATCH][ERROR] 输出目录已经有一次会话：{out_dir}；请换一个空目录或 --out-dir", file=sys.stderr)
        return 2
    try:
        monitor = Monitor(args, DBReader(db_path), out_dir, exe)
    except OSError as exc:
        print(f"[HANZI-WATCH][ERROR] 无法创建会话文件：{exc}", file=sys.stderr)
        return 2
    return monitor.run()


if __name__ == "__main__":
    raise SystemExit(main())
