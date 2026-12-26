#!/usr/bin/env python3
"""
Full end-to-end automated test suite for Rune TUI Remote Agent Worker (Phase 1 + Phase 2).
Uses only Python 3 standard library + a local mock OpenAI-compatible SSE server.
Spawns the real `rune notes` binary with an isolated temporary HOME and rune.toml.

Usage:
  python3 tests/worker_e2e.py
  python3 tests/worker_e2e.py --bin ./target/release/rune
"""
import argparse
import http.client
import json
import os
import queue
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PASS = 0
FAIL = 0


def ok(name):
    global PASS
    PASS += 1
    print(f"  \033[32m✓\033[0m {name}")


def fail(name, reason=""):
    global FAIL
    FAIL += 1
    print(f"  \033[31m✗\033[0m {name}" + (f" ({reason})" if reason else ""))


def assert_eq(actual, expected, name):
    if actual == expected:
        ok(name)
    else:
        fail(name, f"expected={expected!r}, got={actual!r}")


def assert_true(cond, name, reason=""):
    if cond:
        ok(name)
    else:
        fail(name, reason)


class MockOpenAIState:
    def __init__(self):
        self.lock = threading.Lock()
        self.requests = []
        self.script = []  # list of callables(req_json) -> list of SSE data dicts

    def enqueue(self, handler):
        with self.lock:
            self.script.append(handler)

    def clear_requests(self):
        with self.lock:
            self.requests.clear()

    def pop_handler(self):
        with self.lock:
            if self.script:
                return self.script.pop(0)
        return None


def make_mock_openai_server(state: MockOpenAIState):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):
            pass

        def do_GET(self):
            if self.path.endswith("/models"):
                body = json.dumps({
                    "object": "list",
                    "data": [{"id": "mock-cloud", "object": "model"}],
                }).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            self.send_response(404)
            self.end_headers()

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length else b"{}"
            try:
                req = json.loads(raw.decode("utf-8"))
            except Exception:
                req = {}
            with state.lock:
                state.requests.append(req)

            handler = state.pop_handler()
            if handler is not None:
                chunks = handler(req)
            else:
                chunks = [
                    {"choices": [{"index": 0, "delta": {"content": "DEFAULT_CLOUD_OK"}, "finish_reason": None}]},
                    {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]},
                ]

            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                for ch in chunks:
                    line = f"data: {json.dumps(ch)}\n\n".encode("utf-8")
                    self.wfile.write(line)
                    self.wfile.flush()
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()
            except BrokenPipeError:
                pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server


def http_req(port, method, path, body=None, cookie=None, timeout=10):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    headers = {}
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if cookie:
        headers["Cookie"] = cookie
    conn.request(method, path, body=data, headers=headers)
    resp = conn.getresponse()
    raw = resp.read().decode("utf-8", errors="replace")
    set_cookies = resp.getheaders()
    conn.close()
    return resp.status, raw, set_cookies


def login_local(port, username, password):
    status, raw, hdrs = http_req(
        port, "POST", "/auth/local", {"username": username, "password": password}
    )
    if status != 200:
        raise RuntimeError(f"login failed for {username}: {status} {raw}")
    sid = None
    for k, v in hdrs:
        if k.lower() == "set-cookie" and "rune_sid=" in v:
            sid = v.split(";", 1)[0]
            break
    if not sid:
        raise RuntimeError(f"no rune_sid cookie for {username}: {hdrs}")
    return sid


class SseClient:
    def __init__(self, port, path, cookie):
        self.port = port
        self.path = path
        self.cookie = cookie
        self.events = queue.Queue()
        self.stop_flag = threading.Event()
        self.status = None
        self.ready = threading.Event()
        self.conn = None
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _run(self):
        try:
            self.conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
            self.conn.request("GET", self.path, headers={"Cookie": self.cookie, "Accept": "text/event-stream"})
            resp = self.conn.getresponse()
            self.status = resp.status
            self.ready.set()
            if resp.status != 200:
                return
            cur_event = None
            cur_data = []
            while not self.stop_flag.is_set():
                line_bytes = resp.fp.readline()
                if not line_bytes:
                    break
                line = line_bytes.decode("utf-8", errors="replace").rstrip("\r\n")
                if line == "":
                    if cur_data:
                        raw_data = "\n".join(cur_data)
                        try:
                            parsed = json.loads(raw_data)
                        except Exception:
                            parsed = raw_data
                        self.events.put((cur_event, parsed))
                    cur_event = None
                    cur_data = []
                elif line.startswith("event:"):
                    cur_event = line[6:].strip()
                elif line.startswith("data:"):
                    cur_data.append(line[5:].lstrip(" "))
        except Exception:
            self.ready.set()
        finally:
            if self.conn:
                try:
                    self.conn.close()
                except Exception:
                    pass

    def wait_event(self, predicate, timeout=8.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            rem = max(0.05, deadline - time.monotonic())
            try:
                ev = self.events.get(timeout=rem)
            except queue.Empty:
                continue
            if predicate(ev):
                return ev
        return None

    def close(self):
        self.stop_flag.set()
        if self.conn:
            try:
                if self.conn.sock:
                    self.conn.sock.shutdown(2)
            except Exception:
                pass
            try:
                self.conn.close()
            except Exception:
                pass


def find_free_port():
    import socket
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def wait_server_ready(port, timeout=10.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            st, _, _ = http_req(port, "GET", "/api/auth/config", timeout=1)
            if st == 200:
                return True
        except Exception:
            time.sleep(0.1)
    return False


def has_delegate_tool(req):
    tools = req.get("tools") or []
    for t in tools:
        fn = t.get("function") if isinstance(t, dict) else None
        if isinstance(fn, dict) and fn.get("name") == "delegate_to_worker":
            return True
    return False


def system_prompt_text(req):
    for m in req.get("messages") or []:
        if m.get("role") == "system":
            c = m.get("content")
            if isinstance(c, str):
                return c
            if isinstance(c, list):
                return "\n".join(p.get("text", "") for p in c if isinstance(p, dict))
    return ""


def last_tool_content(req):
    for m in reversed(req.get("messages") or []):
        if m.get("role") == "tool":
            return m.get("content") or ""
    return ""


def load_messages(db_path, note_id, session_id="main"):
    conn = sqlite3.connect(db_path)
    cur = conn.cursor()
    cur.execute(
        "SELECT role, nickname, content, model, thinking, is_worker FROM messages "
        "WHERE note_id = ? AND session_id = ? ORDER BY id ASC",
        (note_id, session_id),
    )
    rows = cur.fetchall()
    conn.close()
    return rows


def run_suite(rune_bin: str):
    if not os.path.exists(rune_bin):
        raise SystemExit(f"Binary not found: {rune_bin} (run: cargo build --features notes,tui)")

    mock_state = MockOpenAIState()
    mock_server = make_mock_openai_server(mock_state)
    mock_port = mock_server.server_address[1]

    tmp_home = tempfile.mkdtemp(prefix="rune_worker_e2e_")
    server_proc = None
    sse_clients = []

    try:
        rune_dir = os.path.join(tmp_home, ".rune")
        os.makedirs(rune_dir, exist_ok=True)
        cfg_path = os.path.join(rune_dir, "rune.toml")
        port = find_free_port()
        with open(cfg_path, "w", encoding="utf-8") as f:
            f.write(f"""
model = "mock-cloud"
provider = "openai"
api_key = "test-key"
base_url = "http://127.0.0.1:{mock_port}/v1"
log_level = "error"

[notes]
bind = "127.0.0.1"
port = {port}
model = "mock-cloud"
cron_jobs = true
agent_skills = false
persona_files = false

[notes.local]
admins = ["alice:pass"]
users = ["bob:pass", "carol:pass"]
guests = ["guest:pass"]
""")

        env = os.environ.copy()
        env["HOME"] = tmp_home
        server_proc = subprocess.Popen(
            [rune_bin, "notes", "--config", cfg_path, "--bind", "127.0.0.1", "--port", str(port)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        if not wait_server_ready(port):
            out, err = server_proc.communicate(timeout=2)
            raise RuntimeError(f"rune notes failed to start:\nstdout={out}\nstderr={err}")

        db_path = os.path.join(rune_dir, "chat.db")
        alice = login_local(port, "alice", "pass")
        bob = login_local(port, "bob", "pass")
        carol = login_local(port, "carol", "pass")
        guest = login_local(port, "guest", "pass")

        st, raw, _ = http_req(port, "POST", "/api/notes", {"name": "TestNote"}, cookie=alice)
        assert_eq(st, 200, "setup: created TestNote")
        note = "TestNote"

        # ── 1. Guest isolation & middleware checks ────────────────────────────
        print("▸ 1. Guest isolation & auth middleware")
        guest_sse = SseClient(port, f"/api/events?note_id={note}", guest)
        sse_clients.append(guest_sse)
        guest_sse.ready.wait(3)

        guest_ws = SseClient(port, f"/api/notes/{note}/workers/stream?name=evil&workspace=x", guest)
        sse_clients.append(guest_ws)
        guest_ws.ready.wait(3)
        assert_eq(guest_ws.status, 403, "guest blocked from workers/stream (403)")

        st_gq, _, _ = http_req(port, "DELETE", f"/api/notes/{note}/workers/weather/queue/fake", cookie=guest)
        assert_eq(st_gq, 403, "guest blocked from queue cancel (403)")

        # Connect alice's private AI-enabled worker: weather (mini)
        alice_sse = SseClient(port, f"/api/events?note_id={note}", alice)
        sse_clients.append(alice_sse)
        alice_sse.ready.wait(3)

        w_query = urllib.parse.urlencode({
            "name": "weather",
            "workspace": "mini",
            "allow_others": "false",
            "allow_ai": "true",
            "description": "local weather lookup",
        })
        weather = SseClient(port, f"/api/notes/{note}/workers/stream?{w_query}", alice)
        sse_clients.append(weather)
        weather.ready.wait(3)
        assert_eq(weather.status, 200, "alice worker weather (mini) connected")

        reg = weather.wait_event(lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "worker_registered")
        assert_true(reg is not None, "received worker_registered event")
        weather_wid = reg[1]["worker_id"]

        wu_ev = alice_sse.wait_event(
            lambda ev: isinstance(ev[1], dict)
            and ev[1].get("type") == "workers_update"
            and len(ev[1].get("workers") or []) > 0
        )
        assert_true(wu_ev is not None, "alice received workers_update with worker")
        w_list = wu_ev[1].get("workers") or [] if wu_ev else []
        assert_eq(len(w_list), 1, "alice sees 1 worker")
        assert_eq(w_list[0].get("allow_ai") if w_list else None, True, "workers_update exposes allow_ai=true")
        assert_eq(w_list[0].get("workspace") if w_list else None, "mini", "workers_update exposes workspace=mini")

        guest_wu = guest_sse.wait_event(lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "workers_update", timeout=0.6)
        assert_true(guest_wu is None, "guest never receives workers_update")

        # ── 2. Phase 1 !weather live streaming + meta + weather (mini) DB ─────
        print("▸ 2. Phase 1 !weather routing & nickname format")
        st, raw, _ = http_req(
            port, "POST", "/api/chat",
            {"note_id": note, "session_id": "main", "content": "!weather 紐約天氣", "nickname": ""},
            cookie=alice,
        )
        assert_eq(st, 200, "!weather chat accepted")
        task_ev = weather.wait_event(lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "worker_task")
        assert_true(task_ev is not None, "weather received worker_task")
        tid = task_ev[1]["task_id"]
        assert_eq(task_ev[1]["origin"], "human", "origin is human")

        ev_path = f"/api/notes/{note}/workers/{weather_wid}/events"
        http_req(port, "POST", ev_path, {"type": "token", "task_id": tid, "content": "NYC 5°C"}, cookie=alice)
        http_req(port, "POST", ev_path, {
            "type": "meta",
            "task_id": tid,
            "model": "openrouter/auto",
            "thinking": "low",
            "tokens_in": 12,
            "tokens_out": 8,
            "context_tokens": 20,
            "context_window": 128000,
            "steps": 1,
            "tool_calls": 0,
            "duration_ms": 150,
        }, cookie=alice)
        http_req(port, "POST", ev_path, {"type": "done", "task_id": tid, "final_text": "NYC 5°C"}, cookie=alice)

        tok_ev = alice_sse.wait_event(
            lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "chat_token" and ev[1].get("is_worker") is True
        )
        assert_true(tok_ev is not None, "alice received worker chat_token")
        assert_eq(tok_ev[1].get("nickname"), "weather (mini)", "chat_token nickname is weather (mini)")

        meta_ev = alice_sse.wait_event(
            lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "chat_meta" and ev[1].get("is_worker") is True
        )
        assert_true(meta_ev is not None, "alice received worker chat_meta")
        assert_eq(meta_ev[1].get("model"), "openrouter/auto", "chat_meta preserves live model")
        assert_eq(meta_ev[1].get("thinking"), "low", "chat_meta preserves live thinking")

        time.sleep(0.15)
        rows = load_messages(db_path, note, "main")
        w_rows = [r for r in rows if r[5] == 1]
        assert_eq(len(w_rows), 1, "DB persisted 1 worker row")
        assert_eq(w_rows[0][1], "weather (mini)", "DB nickname is weather (mini)")
        assert_eq(w_rows[0][3], "openrouter/auto", "DB model is openrouter/auto")
        assert_eq(w_rows[0][4], "low", "DB thinking is low")

        # ── 3. Phase 1 Queue cancel RBAC via real auth_middleware ─────────────
        print("▸ 3. Phase 1 queue cancel RBAC through auth_middleware")
        s_query = urllib.parse.urlencode({
            "name": "shared",
            "workspace": "lab",
            "allow_others": "true",
            "allow_ai": "false",
        })
        shared = SseClient(port, f"/api/notes/{note}/workers/stream?{s_query}", alice)
        sse_clients.append(shared)
        shared.ready.wait(3)
        s_reg = shared.wait_event(lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "worker_registered")
        shared_wid = s_reg[1]["worker_id"]
        shared_ev_path = f"/api/notes/{note}/workers/{shared_wid}/events"

        bob_sse = SseClient(port, f"/api/events?note_id={note}", bob)
        sse_clients.append(bob_sse)
        bob_sse.ready.wait(3)

        http_req(port, "POST", "/api/chat", {"note_id": note, "session_id": "q-sess", "content": "!shared hold", "nickname": ""}, cookie=alice)
        hold_ev = shared.wait_event(lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "worker_task")
        hold_tid = hold_ev[1]["task_id"]

        http_req(port, "POST", "/api/chat", {"note_id": note, "session_id": "q-sess", "content": "!shared bob-job", "nickname": ""}, cookie=bob)
        q_ev = bob_sse.wait_event(
            lambda ev: isinstance(ev[1], dict)
            and ev[1].get("type") == "workers_update"
            and any(w.get("name") == "shared" and w.get("my_queued_items") for w in ev[1].get("workers", []))
        )
        assert_true(q_ev is not None, "bob sees own queued item in workers_update")
        bob_q_tid = next(w for w in q_ev[1]["workers"] if w["name"] == "shared")["my_queued_items"][0]["task_id"]

        # Carol (non-caller) must get 403
        st_carol, _, _ = http_req(port, "DELETE", f"/api/notes/{note}/workers/shared/queue/{bob_q_tid}", cookie=carol)
        assert_eq(st_carol, 403, "carol rejected cancelling bob's queued item (403)")

        # Bob (caller, non-admin User) MUST pass auth_middleware and get 200
        st_bob, _, _ = http_req(port, "DELETE", f"/api/notes/{note}/workers/shared/queue/{bob_q_tid}", cookie=bob)
        assert_eq(st_bob, 200, "bob cancelled own queued item through auth_middleware (200)")

        http_req(port, "POST", shared_ev_path, {"type": "done", "task_id": hold_tid, "final_text": "HOLD_DONE"}, cookie=alice)
        time.sleep(0.1)

        # ── 4. Phase 2 delegate_to_worker E2E + 16 KB truncation ──────────────
        print("▸ 4. Phase 2 delegate_to_worker E2E & 16 KB truncation")
        mock_state.clear_requests()
        mock_state.enqueue(lambda _req: [
            {
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_del_1",
                            "type": "function",
                            "function": {
                                "name": "delegate_to_worker",
                                "arguments": json.dumps({"worker_name": "weather", "prompt": "check nyc detail"}),
                            },
                        }]
                    },
                    "finish_reason": None,
                }]
            },
            {"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]},
        ])
        mock_state.enqueue(lambda _req: [
            {"choices": [{"index": 0, "delta": {"content": "CLOUD_SUMMARY_OK"}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]},
        ])

        ai_sess = "ai-e2e"
        http_req(port, "POST", "/api/chat", {"note_id": note, "session_id": ai_sess, "content": "查一下本機天氣", "nickname": ""}, cookie=alice)
        del_task = weather.wait_event(
            lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "worker_task" and ev[1].get("origin") == "ai_delegate"
        )
        assert_true(del_task is not None, "weather received ai_delegate worker_task")
        del_tid = del_task[1]["task_id"]

        # Verify first OpenAI request exposed delegate_to_worker and weather metadata
        assert_true(len(mock_state.requests) >= 1, "mock OpenAI received alice request")
        req1 = mock_state.requests[0]
        assert_true(has_delegate_tool(req1), "delegate_to_worker tool exposed to alice")
        assert_true("weather" in system_prompt_text(req1), "weather listed in alice system prompt")

        # Return > 16 KB output to verify truncation
        oversized = "W" * (20 * 1024)
        http_req(port, "POST", ev_path, {"type": "done", "task_id": del_tid, "final_text": oversized}, cookie=alice)

        # Wait for cloud summary
        deadline = time.monotonic() + 8.0
        ai_rows = []
        while time.monotonic() < deadline:
            ai_rows = load_messages(db_path, note, ai_sess)
            if any("CLOUD_SUMMARY_OK" in r[2] for r in ai_rows):
                break
            time.sleep(0.1)

        assert_true(any("CLOUD_SUMMARY_OK" in r[2] for r in ai_rows), "cloud AI finished summarizing delegate result")
        assert_true(not any(r[5] == 1 for r in ai_rows), "ai_delegate wrote NO separate is_worker message row")
        assert_true(len(mock_state.requests) >= 2, "mock OpenAI received tool result turn")
        tool_out = last_tool_content(mock_state.requests[1])
        assert_true("[truncated to 16 KB]" in tool_out, "delegate_to_worker truncated >16KB output")
        assert_true(len(tool_out.encode("utf-8")) <= 16 * 1024 + 64, "tool output capped near 16 KB")

        # ── 5. Phase 2 allow_others=false, allow_ai=true second-user isolation
        print("▸ 5. Phase 2 second-user isolation (allow_others=false, allow_ai=true)")
        mock_state.clear_requests()
        bob_sess = "bob-iso"
        http_req(port, "POST", "/api/chat", {"note_id": note, "session_id": bob_sess, "content": "hello cloud", "nickname": ""}, cookie=bob)
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline and not mock_state.requests:
            time.sleep(0.05)
        assert_true(len(mock_state.requests) >= 1, "mock OpenAI received bob request")
        bob_req = mock_state.requests[0]
        assert_true(not has_delegate_tool(bob_req), "bob CANNOT see delegate_to_worker tool")
        assert_true("weather" not in system_prompt_text(bob_req), "bob system prompt hides private weather worker")
        time.sleep(0.15)

        # ── 6. Phase 2 task_cancelled (TUI Ctrl+Q -> Delete on ai_delegate) ───
        print("▸ 6. Phase 2 TUI cancels active ai_delegate task")
        mock_state.clear_requests()
        mock_state.enqueue(lambda _req: [
            {
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_del_cancel",
                            "type": "function",
                            "function": {
                                "name": "delegate_to_worker",
                                "arguments": json.dumps({"worker_name": "weather", "prompt": "slow job"}),
                            },
                        }]
                    },
                    "finish_reason": None,
                }]
            },
            {"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]},
        ])
        mock_state.enqueue(lambda _req: [
            {"choices": [{"index": 0, "delta": {"content": "HANDLED_WORKER_CANCEL"}, "finish_reason": None}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]},
        ])

        cancel_sess = "ai-cancel"
        http_req(port, "POST", "/api/chat", {"note_id": note, "session_id": cancel_sess, "content": "run slow worker job", "nickname": ""}, cookie=alice)
        c_task = weather.wait_event(
            lambda ev: isinstance(ev[1], dict) and ev[1].get("type") == "worker_task" and ev[1].get("origin") == "ai_delegate"
        )
        assert_true(c_task is not None, "weather received second ai_delegate task")
        http_req(port, "POST", ev_path, {"type": "task_cancelled", "task_id": c_task[1]["task_id"]}, cookie=alice)

        deadline = time.monotonic() + 8.0
        c_rows = []
        while time.monotonic() < deadline:
            c_rows = load_messages(db_path, note, cancel_sess)
            if any("HANDLED_WORKER_CANCEL" in r[2] for r in c_rows):
                break
            time.sleep(0.1)
        assert_true(any("HANDLED_WORKER_CANCEL" in r[2] for r in c_rows), "cloud AI resumed cleanly after task_cancelled")
        assert_true(len(mock_state.requests) >= 2, "mock OpenAI received cancellation tool result")
        cancel_tool_out = last_tool_content(mock_state.requests[1])
        assert_true("Cancelled by worker" in cancel_tool_out, "cloud AI received 'Cancelled by worker' tool error")

        # ── 7. Phase 2 Cron isolation ─────────────────────────────────────────
        print("▸ 7. Phase 2 Cron isolation")
        mock_state.clear_requests()
        st_jc, raw_jc, _ = http_req(
            port, "POST", f"/api/notes/{note}/jobs",
            {
                "name": "iso-check",
                "schedule_type": "interval",
                "schedule_value": "1h",
                "prompt": "cron check",
                "silent_if_no_action": False,
                "enabled": True,
            },
            cookie=alice,
        )
        assert_eq(st_jc, 201, f"created cron job ({raw_jc[:120]})")
        job_data = json.loads(raw_jc)
        job_id = (job_data.get("job") or job_data.get("data") or job_data).get("id")
        assert_true(bool(job_id), f"cron job returned id={job_id!r}")

        st_jr, raw_jr, _ = http_req(port, "POST", f"/api/notes/{note}/jobs/{job_id}/run", {}, cookie=alice)
        assert_eq(st_jr, 200, f"triggered cron job ({raw_jr[:120]})")

        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline and not mock_state.requests:
            time.sleep(0.05)
        assert_true(len(mock_state.requests) >= 1, "mock OpenAI received cron job request")
        cron_req = mock_state.requests[0]
        assert_true(not has_delegate_tool(cron_req), "cron job CANNOT see delegate_to_worker tool")
        assert_true("weather" not in system_prompt_text(cron_req), "cron system prompt hides weather worker")

    finally:
        for c in sse_clients:
            c.close()
        if server_proc:
            server_proc.terminate()
            try:
                server_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server_proc.kill()
        mock_server.shutdown()
        shutil.rmtree(tmp_home, ignore_errors=True)

    print("")
    print(f"Summary: {PASS} passed, {FAIL} failed")
    return 0 if FAIL == 0 else 1


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", default="./target/debug/rune", help="Path to rune binary")
    args = parser.parse_args()
    sys.exit(run_suite(args.bin))


if __name__ == "__main__":
    main()
